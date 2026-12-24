//! Native multi-theme docked overlay UI for `phoenix_stereo_hook.dll`.
//!
//! Runs on a dedicated Win32 GUI thread inside `Discord.exe` as a non-activating popup
//! owned by Discord Phoenix's main window (`GWLP_HWNDPARENT`):
//!   - 5 selectable live themes persisted in `phoenix_stereo.ini` (`ui_theme`):
//!       * 01 Discord Mana Native (default)
//!       * 02 Teenage Engineering Field OLED (24-segment LED ladder + OLED)
//!       * 04 19" Analog VU Studio Rack (twin animated needle VU meters + rack screws)
//!       * 18 Hi-Fi Desktop DAC / OLED (big amber OLED + interactive rotary gain knob)
//!       * 04+ Analog VU Rack Rotary (twin needle VU meters + interactive rotary gain knob)
//!   - One-click Windows WASAPI capture format check (warns if Mono / non-48 kHz; opens mmsys.cpl)
//!   - 3 clean tabs (`Main` | `DSP` | `Codec`)
//!   - Global hotkey: `Alt+Shift+S` (hide/show)
//!   - In-app 1-click Auto-Updater screen (`Download & Install`)

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use phoenix_stereo_shared::{
    updater::{
        self, AnnouncementDisplay, AnnouncementInfo, AnnouncementLevel, UpdateImportance,
        UpdateInfo,
    },
    AudioProfile, LoudMicProfile, StereoConfig, UiTheme, GATE_BOOST_PRESETS, GATE_OFF_DB,
    MAX_EQ_DB, MAX_GAIN_DB, MAX_MID_BOOST_DB, MAX_PRESENCE_DB, MIN_EQ_DB, MIN_GAIN_DB,
};

use crate::wasapi::{self, WasapiMicInfo};
use crate::win32::*;

// ---------------------------------------------------------------------------
// Public interface & telemetry snapshot
// ---------------------------------------------------------------------------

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
// Tokyo Night Palette & Geometry (logical 96-DPI px)
// ---------------------------------------------------------------------------

const CLASS_NAME: &str = "PhoenixStereoOverlayWnd";
const TIMER_SYNC: usize = 1;
const TIMER_TELEMETRY: usize = 2;

const HOTKEY_TOGGLE_UI: i32 = 0x5354; // Alt+Shift+S

const PILL_W: i32 = 186;
const PILL_H: i32 = 32;
const PANEL_W: i32 = 320;
const PANEL_H: i32 = 516;
const ANNOUNCEMENT_EXTRA_H: i32 = 32;
const DT_END_ELLIPSIS: DWORD = 0x0000_8000;

const GAIN_PRESETS: [i16; 5] = [0, 6, 12, 18, 24];
const GAIN_LABELS: [&str; 5] = ["0 dB", "+6 dB", "+12 dB", "+18 dB", "+24 dB"];

const GATE_BOOST_ALL_LABELS: [&str; 5] = ["1x", "2x", "5x", "10x", "20x"];

const HAAS_PRESETS: [u8; 5] = [0, 4, 8, 12, 18];
const HAAS_LABELS: [&str; 5] = ["Off", "4ms", "8ms", "12ms", "18ms"];

const GATE_PRESETS: [i16; 5] = [GATE_OFF_DB, -50, -42, -34, -26];
const GATE_LABELS: [&str; 5] = ["Off", "-50", "-42", "-34", "-26"];

const BITRATE_PRESETS: [u16; 6] = [0, 128, 192, 256, 320, 510];
const BITRATE_LABELS: [&str; 6] = ["Auto", "128k", "192k", "256k", "320k", "510k"];

const TOGGLE_LABELS: [&str; 9] = [
    "CBR (OFF = Constrained VBR)",
    "Force CELT Only",
    "Music Signal Tuning",
    "Fullband (20 kHz)",
    "Disable DTX (No Cutouts)",
    "Max Precision (C10 · 24-bit)",
    "APM Stereo Guard",
    "Mic Test Stereo (Self-Test)",
    "Voice Messages Stereo",
];

const COL_WHITE: COLORREF = rgb(0xFF, 0xFF, 0xFF);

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

#[derive(Clone, Copy)]
struct ThemePalette {
    bg: COLORREF,
    surface: COLORREF,
    inset: COLORREF,
    hover: COLORREF,
    border: COLORREF,
    text: COLORREF,
    bright: COLORREF,
    muted: COLORREF,
    subtle: COLORREF,
    sky: COLORREF,
    purple: COLORREF,
    rose: COLORREF,
    lime: COLORREF,
    gold: COLORREF,
    track_off: COLORREF,
    on_accent: COLORREF,
    hdr_bg: COLORREF,
    card_r: i32,
    btn_r: i32,
    keycap_lip: bool,
}

fn theme_palette(theme: UiTheme) -> ThemePalette {
    match theme {
        // 01 · Discord Mana Native (Default)
        UiTheme::Mana => ThemePalette {
            bg: rgb(0x11, 0x12, 0x14),
            surface: rgb(0x1A, 0x1B, 0x1E),
            inset: rgb(0x0E, 0x0F, 0x12),
            hover: rgb(0x2B, 0x2D, 0x31),
            border: rgb(0x2D, 0x30, 0x37),
            text: rgb(0xDB, 0xDE, 0xE1),
            bright: rgb(0xF2, 0xF3, 0xF5),
            muted: rgb(0x94, 0x9B, 0xA4),
            subtle: rgb(0x6D, 0x6F, 0x78),
            sky: rgb(0x58, 0x65, 0xF2),     // Discord Blurple
            purple: rgb(0x58, 0x65, 0xF2),  // Discord Blurple
            rose: rgb(0xF2, 0x3F, 0x43),    // Discord Red
            lime: rgb(0x23, 0xA5, 0x5A),    // Discord Emerald
            gold: rgb(0xF0, 0xB2, 0x32),    // Discord Amber
            track_off: rgb(0x4E, 0x50, 0x58),
            on_accent: rgb(0xFF, 0xFF, 0xFF),
            hdr_bg: rgb(0x18, 0x19, 0x1D),
            card_r: 8,
            btn_r: 5,
            keycap_lip: false,
        },
        // 02 · Teenage Engineering Field OLED
        UiTheme::FieldOled => ThemePalette {
            bg: rgb(0x18, 0x18, 0x1A),
            surface: rgb(0x22, 0x22, 0x25),
            inset: rgb(0x0A, 0x0A, 0x0C),
            hover: rgb(0x2F, 0x2F, 0x34),
            border: rgb(0x3A, 0x3A, 0x40),
            text: rgb(0xE8, 0xE8, 0xE2),
            bright: rgb(0xF5, 0xF5, 0xEE),
            muted: rgb(0x8E, 0x8E, 0x88),
            subtle: rgb(0x62, 0x62, 0x5E),
            sky: rgb(0xFF, 0x55, 0x00),     // TE Safety Orange
            purple: rgb(0xF2, 0xC9, 0x4C),  // TE Ochre Yellow
            rose: rgb(0xFF, 0x3B, 0x30),    // Signal Red
            lime: rgb(0x4A, 0xDE, 0x80),    // LED Mint
            gold: rgb(0xF2, 0xC9, 0x4C),    // LED Yellow
            track_off: rgb(0x3B, 0x3B, 0x42),
            on_accent: rgb(0x11, 0x11, 0x12),
            hdr_bg: rgb(0x22, 0x22, 0x25),
            card_r: 4,
            btn_r: 3,
            keycap_lip: true,
        },
        // 04 · 19" Analog VU Studio Rack (and 04+ Rotary copy)
        UiTheme::AnalogVu | UiTheme::AnalogRotary => ThemePalette {
            bg: rgb(0x1B, 0x1E, 0x23),
            surface: rgb(0x23, 0x27, 0x2E),
            inset: rgb(0x11, 0x13, 0x16),
            hover: rgb(0x30, 0x36, 0x40),
            border: rgb(0x3B, 0x41, 0x4B),
            text: rgb(0xD8, 0xD5, 0xCC),
            bright: rgb(0xED, 0xEA, 0xE1),
            muted: rgb(0x8D, 0x93, 0x9E),
            subtle: rgb(0x61, 0x67, 0x73),
            sky: rgb(0xF5, 0xB9, 0x51),     // Warm VU Amber
            purple: rgb(0xF5, 0xB9, 0x51),  // Warm VU Amber
            rose: rgb(0xE5, 0x48, 0x4D),    // Peak Crimson
            lime: rgb(0x46, 0xC9, 0x78),    // Console Emerald
            gold: rgb(0xF5, 0xB9, 0x51),    // Warm Amber
            track_off: rgb(0x3A, 0x40, 0x4A),
            on_accent: rgb(0x16, 0x12, 0x0B),
            hdr_bg: rgb(0x26, 0x2B, 0x33),
            card_r: 5,
            btn_r: 3,
            keycap_lip: false,
        },
        // 18 · Hi-Fi Desktop DAC / OLED Monolith
        UiTheme::DacOled => ThemePalette {
            bg: rgb(0x0D, 0x0E, 0x11),
            surface: rgb(0x14, 0x16, 0x1B),
            inset: rgb(0x06, 0x07, 0x09),
            hover: rgb(0x1E, 0x21, 0x29),
            border: rgb(0x2A, 0x2D, 0x36),
            text: rgb(0xD4, 0xD6, 0xDC),
            bright: rgb(0xF4, 0xF4, 0xF5),
            muted: rgb(0x8B, 0x8F, 0x99),
            subtle: rgb(0x55, 0x59, 0x63),
            sky: rgb(0xF5, 0x9E, 0x0B),     // OLED Amber
            purple: rgb(0xFC, 0xD3, 0x4D),  // OLED Amber Hi
            rose: rgb(0xF4, 0x3F, 0x5E),    // Clip Crimson
            lime: rgb(0x34, 0xD3, 0x99),    // Active Mint
            gold: rgb(0xFC, 0xD3, 0x4D),    // OLED Gold
            track_off: rgb(0x2B, 0x2E, 0x38),
            on_accent: rgb(0x17, 0x0F, 0x02),
            hdr_bg: rgb(0x12, 0x14, 0x19),
            card_r: 10,
            btn_r: 6,
            keycap_lip: false,
        },
    }
}

// ---------------------------------------------------------------------------
// Tabs, Sliders & Hit-testing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Main = 0,
    Dsp = 1,
    LoudMic = 2,
    Codec = 3,
    Theme = 4,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Gain,
    Width,
    Balance,
    EqBass,
    EqMid,
    EqTreble,
    LoudMax,
    LoudOtt,
    LoudPresence,
    LoudSat,
    LoudMid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitZone {
    None,
    PillBody,
    HeaderDrag,
    HeaderThemeCycle,
    BtnMinimize,
    BtnHide,
    UpdateHeaderPill,
    WasapiStrip,
    WasapiRecheck,
    TabBtn(Tab),
    // Main tab
    MasterToggle,
    ProfileBtn(usize),
    GainPreset(usize),
    RotaryGain,
    HardClipToggle,
    SoftLimBtn,
    HardLimBtn,
    GainResetBtn,
    ThemeBtn(usize),
    // DSP tab
    SwapLrToggle,
    HaasPreset(usize),
    EqResetBtn,
    HpfToggle,
    CompToggle,
    GatePreset(usize),
    // LoudMic tab
    LoudMicToggle,
    LoudMicProfileBtn(usize),
    LoudMaxToggle,
    LoudOttToggle,
    LoudPresToggle,
    LoudSatToggle,
    LoudMidToggle,
    LoudRawApmToggle,
    LoudGatePreset(usize),
    // Sliders
    Slider(SliderKind),
    // Codec tab
    BitratePreset(usize),
    CodecToggle(usize),
    OpenSoundBtn,
    CheckUpdateBtn,
    // Footer & Update screen
    CreditsLink,
    AnnouncementAction,
    AnnouncementDismiss,
    UpdateInstallBtn,
    UpdateOpenBtn,
    UpdateDismissBtn,
}

struct Fonts {
    title: HFONT,
    hero: HFONT,
    ver: HFONT,
    bold: HFONT,
    bold_underline: HFONT,
    reg: HFONT,
    small: HFONT,
    tiny: HFONT,
    mono_bold: HFONT,
    mono_tiny: HFONT,
}

impl Fonts {
    unsafe fn create(dpi: i32) -> Self {
        let mk = |pt_px: i32, weight: i32, underline: DWORD, face: &str| -> HFONT {
            let h = -((pt_px * dpi + 48) / 96);
            let wface = wide_z(face);
            unsafe {
                CreateFontW(
                    h,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    underline,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    DEFAULT_PITCH,
                    wface.as_ptr(),
                )
            }
        };
        Self {
            title: mk(14, FW_BOLD, 0, "Segoe UI"),
            hero: mk(17, FW_BOLD, 0, "Segoe UI"),
            ver: mk(18, FW_BOLD, 0, "Consolas"),
            bold: mk(12, FW_SEMIBOLD, 0, "Segoe UI"),
            bold_underline: mk(12, FW_SEMIBOLD, 1, "Segoe UI"),
            reg: mk(12, FW_NORMAL, 0, "Segoe UI"),
            small: mk(11, FW_NORMAL, 0, "Segoe UI"),
            tiny: mk(10, FW_SEMIBOLD, 0, "Segoe UI"),
            mono_bold: mk(11, FW_BOLD, 0, "Consolas"),
            mono_tiny: mk(9, FW_BOLD, 0, "Consolas"),
        }
    }

    unsafe fn destroy(&mut self) {
        for f in [
            self.title,
            self.hero,
            self.ver,
            self.bold,
            self.bold_underline,
            self.reg,
            self.small,
            self.tiny,
            self.mono_bold,
            self.mono_tiny,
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
    old_bmp: HGDIOBJ,
    w: i32,
    h: i32,
}

impl BackBuffer {
    const fn empty() -> Self {
        Self {
            dc: core::ptr::null_mut(),
            bmp: core::ptr::null_mut(),
            old_bmp: core::ptr::null_mut(),
            w: 0,
            h: 0,
        }
    }

    unsafe fn ensure(&mut self, hdc_screen: HDC, w: i32, h: i32) -> HDC {
        if !self.dc.is_null() && self.w == w && self.h == h {
            return self.dc;
        }
        unsafe { self.destroy() };
        let dc = unsafe { CreateCompatibleDC(hdc_screen) };
        let bmp = unsafe { CreateCompatibleBitmap(hdc_screen, w, h) };
        let old_bmp = unsafe { SelectObject(dc, bmp) };
        unsafe { SetBkMode(dc, TRANSPARENT) };
        self.dc = dc;
        self.bmp = bmp;
        self.old_bmp = old_bmp;
        self.w = w;
        self.h = h;
        dc
    }

    unsafe fn destroy(&mut self) {
        if !self.dc.is_null() {
            unsafe {
                if !self.old_bmp.is_null() {
                    SelectObject(self.dc, self.old_bmp);
                }
                if !self.bmp.is_null() {
                    DeleteObject(self.bmp);
                }
                DeleteDC(self.dc);
            }
            self.dc = core::ptr::null_mut();
            self.bmp = core::ptr::null_mut();
            self.old_bmp = core::ptr::null_mut();
            self.w = 0;
            self.h = 0;
        }
    }
}

struct UiState {
    hwnd: HWND,
    owner: HWND,
    dpi: i32,
    cfg: StereoConfig,
    tab: Tab,
    telemetry: TelemetrySnapshot,
    meter_l: f32,
    meter_r: f32,
    vu_l: f32,
    vu_r: f32,
    peak_hold_l: f32,
    peak_hold_r: f32,
    smooth_corr: f32,
    user_hidden: bool,
    shown: bool,
    master_dirty: bool,
    slider_dirty: bool,
    telemetry_fast: bool,
    hover: HitZone,
    tracking_mouse: bool,
    dragging_window: bool,
    dragging_slider: Option<SliderKind>,
    dragging_rotary: bool,
    rotary_start_y: i32,
    rotary_start_gain: i16,
    drag_moved: bool,
    drag_start_cursor: POINT,
    drag_start_offset_x: i32,
    drag_start_offset_y: i32,
    last_rect: RECT,
    last_active: bool,
    last_clipping: bool,
    last_gate_closed: bool,
    last_true_stereo: bool,
    last_bitrate_kbps: u32,
    last_hooks_active: u32,
    last_waiting_media: bool,
    last_encoder_epoch: u64,
    last_wasapi: WasapiMicInfo,
    last_upd_msg: String,
    last_upd_flags: (bool, bool, bool, bool, bool),
    toast_text: String,
    toast_until_tick: u64,
    update_info: Option<UpdateInfo>,
    update_screen: bool,
    update_dismissed: bool,
    update_auto_expanded: bool,
    announcement: Option<AnnouncementInfo>,
    last_ann_gen: u64,
    fonts: Fonts,
    backbuf: BackBuffer,
}

impl UiState {
    unsafe fn new(hwnd: HWND) -> Self {
        let dpi = unsafe { get_system_dpi() };
        let cfg = crate::get_config();
        let fonts = unsafe { Fonts::create(dpi) };
        let update_info = crate::available_update();
        let update_screen = update_info.is_some();
        let update_auto_expanded = update_screen && cfg.ui_minimized;
        let announcement = crate::current_announcement();
        let last_ann_gen = crate::announcement_generation();
        let snap = crate::read_telemetry();
        Self {
            hwnd,
            owner: core::ptr::null_mut(),
            dpi,
            cfg,
            tab: Tab::Main,
            telemetry: snap,
            meter_l: 0.0,
            meter_r: 0.0,
            vu_l: 0.0,
            vu_r: 0.0,
            peak_hold_l: 0.0,
            peak_hold_r: 0.0,
            smooth_corr: 0.0,
            user_hidden: false,
            shown: false,
            master_dirty: false,
            slider_dirty: false,
            telemetry_fast: false,
            hover: HitZone::None,
            tracking_mouse: false,
            dragging_window: false,
            dragging_slider: None,
            dragging_rotary: false,
            rotary_start_y: 0,
            rotary_start_gain: 0,
            drag_moved: false,
            drag_start_cursor: POINT::default(),
            drag_start_offset_x: 0,
            drag_start_offset_y: 0,
            last_rect: RECT::default(),
            last_active: false,
            last_clipping: false,
            last_gate_closed: false,
            last_true_stereo: false,
            last_bitrate_kbps: 0,
            last_hooks_active: snap.hooks_active,
            last_waiting_media: snap.waiting_media,
            last_encoder_epoch: snap.encoder_epoch,
            last_wasapi: snap.wasapi,
            last_upd_msg: String::new(),
            last_upd_flags: (false, false, false, false, false),
            toast_text: String::new(),
            toast_until_tick: 0,
            update_info,
            update_screen,
            update_dismissed: false,
            update_auto_expanded,
            announcement,
            last_ann_gen,
            fonts,
            backbuf: BackBuffer::empty(),
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_text = msg.into();
        self.toast_until_tick = unsafe { GetTickCount64() } + 1900;
        unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
    }

    fn active_toast(&self) -> Option<&str> {
        if self.toast_text.is_empty() {
            return None;
        }
        let now = unsafe { GetTickCount64() };
        if now < self.toast_until_tick {
            Some(&self.toast_text)
        } else {
            None
        }
    }

    #[inline]
    fn is_critical_update(&self) -> bool {
        self.update_info
            .as_ref()
            .map(|u| u.importance == UpdateImportance::Critical)
            .unwrap_or(false)
    }

    #[inline]
    fn is_minimized(&self) -> bool {
        if self.is_critical_update() || self.is_fullscreen_announcement() {
            return false;
        }
        self.cfg.ui_minimized && !self.update_auto_expanded
    }

    #[inline]
    fn s(&self, logical_px: i32) -> i32 {
        (logical_px * self.dpi + 48) / 96
    }

    #[inline]
    fn to_logical(&self, phys_px: i32) -> i32 {
        (phys_px * 96 + self.dpi / 2) / self.dpi
    }

    #[inline]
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

    #[inline]
    fn is_fullscreen_announcement(&self) -> bool {
        self.visible_announcement()
            .map(|a| a.display == AnnouncementDisplay::Fullscreen)
            .unwrap_or(false)
    }

    #[inline]
    fn is_locked_fullscreen_announcement(&self) -> bool {
        self.visible_announcement()
            .map(|a| a.display == AnnouncementDisplay::Fullscreen && !a.dismissible)
            .unwrap_or(false)
    }

    #[inline]
    fn has_bottom_announcement_banner(&self) -> bool {
        self.visible_announcement()
            .map(|a| a.display == AnnouncementDisplay::Banner)
            .unwrap_or(false)
    }

    #[inline]
    fn panel_height(&self) -> i32 {
        if self.has_bottom_announcement_banner() {
            PANEL_H + ANNOUNCEMENT_EXTRA_H
        } else {
            PANEL_H
        }
    }

    #[inline]
    fn desired_size(&self) -> (i32, i32) {
        if self.is_minimized() {
            (self.s(PILL_W), self.s(PILL_H))
        } else {
            (self.s(PANEL_W), self.s(self.panel_height()))
        }
    }

    #[inline]
    fn pal(&self) -> ThemePalette {
        theme_palette(self.cfg.ui_theme)
    }

    unsafe fn apply_theme(&mut self, theme: UiTheme) {
        if self.cfg.ui_theme == theme {
            return;
        }
        self.cfg.ui_theme = theme;
        self.hover = HitZone::None;
        let border = self.pal().border;
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_BORDER_COLOR,
                (&border as *const COLORREF) as *const c_void,
                core::mem::size_of::<COLORREF>() as DWORD,
            );
        }
        self.commit_config();
        self.show_toast(format!("Theme: {}", theme.label()));
    }

    fn commit_config(&mut self) {
        self.slider_dirty = false;
        if self.cfg.gain_db > 0 {
            self.cfg.boost_hotkey_db = self.cfg.gain_db;
        }
        crate::update_config(self.cfg.clone());
    }

    fn hit_test(&self, lx: i32, ly: i32) -> HitZone {
        if self.is_minimized() {
            if (0..=PILL_W).contains(&lx) && (0..=PILL_H).contains(&ly) {
                return HitZone::PillBody;
            }
            return HitZone::None;
        }

        let locked_screen = self.is_critical_update() || self.is_locked_fullscreen_announcement();
        if !self.update_screen && !self.is_fullscreen_announcement() && !locked_screen && in_rect(lx, ly, 230, 9, 254, 33) {
            return HitZone::HeaderThemeCycle;
        }
        if !locked_screen && !self.is_fullscreen_announcement() && in_rect(lx, ly, 258, 9, 282, 33) {
            return HitZone::BtnMinimize;
        }
        if !self.is_locked_fullscreen_announcement() && in_rect(lx, ly, 286, 9, 310, 33) {
            return HitZone::BtnHide;
        }
        if !self.update_screen
            && !self.is_fullscreen_announcement()
            && self.update_info.is_some()
            && in_rect(lx, ly, 138, 11, 224, 30)
        {
            return HitZone::UpdateHeaderPill;
        }
        if in_rect(lx, ly, 0, 0, PANEL_W, 40) {
            return HitZone::HeaderDrag;
        }

        // Update screen hit zones
        if (self.update_screen || self.is_critical_update()) && self.update_info.is_some() {
            if in_rect(lx, ly, 22, 294, 298, 336) {
                return HitZone::UpdateInstallBtn;
            }
            if self.is_critical_update() {
                if in_rect(lx, ly, 22, 344, 298, 378) {
                    return HitZone::UpdateOpenBtn;
                }
            } else {
                if in_rect(lx, ly, 22, 344, 156, 378) {
                    return HitZone::UpdateOpenBtn;
                }
                if in_rect(lx, ly, 164, 344, 298, 378) {
                    return HitZone::UpdateDismissBtn;
                }
            }
            if in_rect(lx, ly, 64, 474, 256, 490) {
                return HitZone::CreditsLink;
            }
            if let Some(ann) = self
                .visible_announcement()
                .filter(|a| a.display == AnnouncementDisplay::Banner)
            {
                if ann.dismissible && in_rect(lx, ly, 290, 513, 307, 537) {
                    return HitZone::AnnouncementDismiss;
                }
                if ann.url.is_some() && in_rect(lx, ly, 12, 510, 308, 540) {
                    return HitZone::AnnouncementAction;
                }
            }
            return HitZone::None;
        }

        // Fullscreen announcement screen hit zones (non-skippable unless `dismissible: true`)
        if let Some(ann) = self
            .visible_announcement()
            .filter(|a| a.display == AnnouncementDisplay::Fullscreen)
        {
            if ann.url.is_some() && in_rect(lx, ly, 22, 336, 298, 380) {
                return HitZone::AnnouncementAction;
            }
            if ann.dismissible && in_rect(lx, ly, 22, 388, 298, 422) {
                return HitZone::AnnouncementDismiss;
            }
            if in_rect(lx, ly, 64, 474, 256, 490) {
                return HitZone::CreditsLink;
            }
            return HitZone::None;
        }

        // WASAPI mic status strip inside Live Signal Card (y = 110..129)
        if in_rect(lx, ly, 278, 110, 304, 129) {
            return HitZone::WasapiRecheck;
        }
        if in_rect(lx, ly, 18, 110, 276, 129) {
            return HitZone::WasapiStrip;
        }

        // 5-Tab bar (y = 138..164): Main | DSP | LOUD | Codec | Theme
        if in_rect(lx, ly, 12, 138, 69, 164) {
            return HitZone::TabBtn(Tab::Main);
        }
        if in_rect(lx, ly, 72, 138, 129, 164) {
            return HitZone::TabBtn(Tab::Dsp);
        }
        if in_rect(lx, ly, 132, 138, 189, 164) {
            return HitZone::TabBtn(Tab::LoudMic);
        }
        if in_rect(lx, ly, 192, 138, 249, 164) {
            return HitZone::TabBtn(Tab::Codec);
        }
        if in_rect(lx, ly, 252, 138, 308, 164) {
            return HitZone::TabBtn(Tab::Theme);
        }

        match self.tab {
            Tab::Main => {
                if self.cfg.ui_theme.uses_rotary() {
                    // Master Stereo card (y = 172..212)
                    if in_rect(lx, ly, 12, 172, 308, 212) {
                        return HitZone::MasterToggle;
                    }
                    // Spacious Rotary Gain Stage (y = 220..348)
                    if in_rect(lx, ly, 18, 226, 130, 340) {
                        return HitZone::RotaryGain;
                    }
                    // Header 0 dB reset pill (x = 256..299, y = 226..242) — hidden while CLIP/LIMIT badge is shown
                    if self.cfg.gain_db != 0
                        && !self.telemetry.clipping
                        && in_rect(lx, ly, 256, 226, 299, 242)
                    {
                        return HitZone::GainResetBtn;
                    }
                    // Row 1: SOFT LIM | HARD CLIP segmented switch (y = 248..274)
                    if in_rect(lx, ly, 138, 248, 217, 274) {
                        return HitZone::SoftLimBtn;
                    }
                    if in_rect(lx, ly, 221, 248, 299, 274) {
                        return HitZone::HardLimBtn;
                    }
                    // Row 2: HPF 80Hz | COMPRESS preamp switches (y = 280..306)
                    if in_rect(lx, ly, 138, 280, 217, 306) {
                        return HitZone::HpfToggle;
                    }
                    if in_rect(lx, ly, 221, 280, 299, 306) {
                        return HitZone::CompToggle;
                    }
                    // Profiles card (y = 356..408 -> pills y = 378..401)
                    let pw = 66;
                    let pgap = 5;
                    for i in 0..AudioProfile::ALL.len() {
                        let bx = 20 + (i as i32) * (pw + pgap);
                        if in_rect(lx, ly, bx, 378, bx + pw, 401) {
                            return HitZone::ProfileBtn(i);
                        }
                    }
                    // Quick Voice Bitrate card (y = 416..468 -> pills y = 439..461)
                    let bw = 44;
                    let bgap = 4;
                    for i in 0..BITRATE_PRESETS.len() {
                        let bx = 18 + (i as i32) * (bw + bgap);
                        if in_rect(lx, ly, bx, 439, bx + bw, 461) {
                            return HitZone::BitratePreset(i);
                        }
                    }
                } else {
                    // Master Stereo card (y = 172..214)
                    if in_rect(lx, ly, 12, 172, 308, 214) {
                        return HitZone::MasterToggle;
                    }
                    // Profiles card (y = 222..276 -> pills y = 246..269)
                    let pw = 66;
                    let pgap = 5;
                    for i in 0..AudioProfile::ALL.len() {
                        let bx = 20 + (i as i32) * (pw + pgap);
                        if in_rect(lx, ly, bx, 246, bx + pw, 269) {
                            return HitZone::ProfileBtn(i);
                        }
                    }
                    // Volume Booster card (y = 284..394)
                    if in_rect(lx, ly, 126, 291, 184, 309) {
                        return HitZone::HardClipToggle;
                    }
                    let btn_w = 52;
                    let btn_gap = 5;
                    for i in 0..GAIN_PRESETS.len() {
                        let bx = 20 + (i as i32) * (btn_w + btn_gap);
                        if in_rect(lx, ly, bx, 318, bx + btn_w, 342) {
                            return HitZone::GainPreset(i);
                        }
                    }
                    if in_rect(lx, ly, 16, 348, 304, 376) {
                        return HitZone::Slider(SliderKind::Gain);
                    }
                    // Quick Voice Bitrate card (y = 402..464 -> pills y = 428..453)
                    let bw = 44;
                    let bgap = 4;
                    for i in 0..BITRATE_PRESETS.len() {
                        let bx = 18 + (i as i32) * (bw + bgap);
                        if in_rect(lx, ly, bx, 428, bx + bw, 453) {
                            return HitZone::BitratePreset(i);
                        }
                    }
                }
            }
            Tab::Dsp => {
                // Spatial Card (y = 170..268)
                if in_rect(lx, ly, 234, 175, 300, 193) {
                    return HitZone::SwapLrToggle;
                }
                if in_rect(lx, ly, 76, 196, 258, 214) {
                    return HitZone::Slider(SliderKind::Width);
                }
                if in_rect(lx, ly, 76, 216, 258, 234) {
                    return HitZone::Slider(SliderKind::Balance);
                }
                let hw = 44;
                let hgap = 4;
                for i in 0..HAAS_PRESETS.len() {
                    let bx = 66 + (i as i32) * (hw + hgap);
                    if in_rect(lx, ly, bx, 240, bx + hw, 260) {
                        return HitZone::HaasPreset(i);
                    }
                }

                // 3-Band EQ Card (y = 274..372)
                if in_rect(lx, ly, 252, 279, 300, 297) {
                    return HitZone::EqResetBtn;
                }
                if in_rect(lx, ly, 76, 301, 258, 321) {
                    return HitZone::Slider(SliderKind::EqBass);
                }
                if in_rect(lx, ly, 76, 323, 258, 343) {
                    return HitZone::Slider(SliderKind::EqMid);
                }
                if in_rect(lx, ly, 76, 345, 258, 365) {
                    return HitZone::Slider(SliderKind::EqTreble);
                }

                // Dynamics Card (y = 378..468)
                if in_rect(lx, ly, 20, 404, 110, 426) {
                    return HitZone::HpfToggle;
                }
                if in_rect(lx, ly, 115, 404, 205, 426) {
                    return HitZone::CompToggle;
                }
                if in_rect(lx, ly, 210, 404, 300, 426) {
                    return HitZone::HardClipToggle;
                }
                let gw = 44;
                let ggap = 4;
                for i in 0..GATE_PRESETS.len() {
                    let bx = 66 + (i as i32) * (gw + ggap);
                    if in_rect(lx, ly, bx, 438, bx + gw, 458) {
                        return HitZone::GatePreset(i);
                    }
                }
            }
            Tab::LoudMic => {
                // Card 1: LoudMic Master + LoudMic-only Profiles (y = 170..234)
                if in_rect(lx, ly, 12, 170, 308, 198) {
                    return HitZone::LoudMicToggle;
                }
                let pw = 66;
                let pgap = 5;
                for i in 0..LoudMicProfile::ALL.len() {
                    let bx = 20 + (i as i32) * (pw + pgap);
                    if in_rect(lx, ly, bx, 202, bx + pw, 226) {
                        return HitZone::LoudMicProfileBtn(i);
                    }
                }

                // Card 2: 5 Loudness Stages (y = 240..396)
                let rows = [
                    (247, HitZone::LoudMaxToggle, SliderKind::LoudMax),
                    (276, HitZone::LoudOttToggle, SliderKind::LoudOtt),
                    (305, HitZone::LoudPresToggle, SliderKind::LoudPresence),
                    (334, HitZone::LoudSatToggle, SliderKind::LoudSat),
                    (363, HitZone::LoudMidToggle, SliderKind::LoudMid),
                ];
                for (ry, tog_hz, s_kind) in rows {
                    if in_rect(lx, ly, 18, ry, 96, ry + 22) {
                        return tog_hz;
                    }
                    if in_rect(lx, ly, 102, ry, 256, ry + 22) {
                        return HitZone::Slider(s_kind);
                    }
                }

                // Card 3: Raw Output Stage (y = 402..468)
                if in_rect(lx, ly, 212, 407, 300, 425) {
                    return HitZone::LoudRawApmToggle;
                }
                let gbw = 45;
                let gbgap = 4;
                for i in 0..GATE_BOOST_PRESETS.len() {
                    let bx = 58 + (i as i32) * (gbw + gbgap);
                    if in_rect(lx, ly, bx, 434, bx + gbw, 458) {
                        return HitZone::LoudGatePreset(i);
                    }
                }
            }
            Tab::Codec => {
                // Voice Bitrate preset pills (y = 194..216)
                let bw = 44;
                let bgap = 4;
                for i in 0..BITRATE_PRESETS.len() {
                    let bx = 18 + (i as i32) * (bw + bgap);
                    if in_rect(lx, ly, bx, 194, bx + bw, 216) {
                        return HitZone::BitratePreset(i);
                    }
                }
                for i in 0..TOGGLE_LABELS.len() {
                    let ry = 230 + (i as i32) * 18;
                    if in_rect(lx, ly, 12, ry, 308, ry + 18) {
                        return HitZone::CodecToggle(i);
                    }
                }
                if in_rect(lx, ly, 18, 406, 108, 432) {
                    return HitZone::OpenSoundBtn;
                }
                if in_rect(lx, ly, 114, 406, 204, 432) {
                    return HitZone::WasapiRecheck;
                }
                if in_rect(lx, ly, 210, 406, 302, 432) {
                    return HitZone::CheckUpdateBtn;
                }
            }
            Tab::Theme => {
                // 5 Theme cards stacked cleanly (y = 172..417, each 44px + 5px gap)
                for i in 0..UiTheme::ALL.len() {
                    let cy = 172 + (i as i32) * 49;
                    if in_rect(lx, ly, 12, cy, 308, cy + 44) {
                        return HitZone::ThemeBtn(i);
                    }
                }
            }
        }

        if in_rect(lx, ly, 64, 474, 256, 490) {
            return HitZone::CreditsLink;
        }
        if let Some(ann) = self
            .visible_announcement()
            .filter(|a| a.display == AnnouncementDisplay::Banner)
        {
            if ann.dismissible && in_rect(lx, ly, 290, 513, 307, 537) {
                return HitZone::AnnouncementDismiss;
            }
            if ann.url.is_some() && in_rect(lx, ly, 12, 510, 308, 540) {
                return HitZone::AnnouncementAction;
            }
        }
        HitZone::None
    }

    fn set_slider_from_logical_x(&mut self, kind: SliderKind, lx: i32, persist: bool) {
        let changed = match kind {
            SliderKind::Gain => {
                let (l, r) = (24, 296);
                let f = (lx.clamp(l, r) - l) as f32 / (r - l) as f32;
                let db = ((MIN_GAIN_DB as f32) + f * ((MAX_GAIN_DB - MIN_GAIN_DB) as f32))
                    .round() as i16;
                let db = db.clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                if self.cfg.gain_db != db {
                    self.cfg.gain_db = db;
                    true
                } else {
                    false
                }
            }
            SliderKind::Width => {
                let (l, r) = (82, 252);
                let f = (lx.clamp(l, r) - l) as f32 / (r - l) as f32;
                let w = ((f * 200.0 / 5.0).round() as u16 * 5).min(200);
                if self.cfg.stereo_width != w {
                    self.cfg.stereo_width = w;
                    true
                } else {
                    false
                }
            }
            SliderKind::Balance => {
                let (l, r) = (82, 252);
                let f = (lx.clamp(l, r) - l) as f32 / (r - l) as f32;
                let mut b = ((-100.0 + f * 200.0) / 5.0).round() as i16 * 5;
                if b.abs() <= 5 {
                    b = 0;
                }
                let b = b.clamp(-100, 100);
                if self.cfg.balance != b {
                    self.cfg.balance = b;
                    true
                } else {
                    false
                }
            }
            SliderKind::EqBass | SliderKind::EqMid | SliderKind::EqTreble => {
                let (l, r) = (82, 252);
                let f = (lx.clamp(l, r) - l) as f32 / (r - l) as f32;
                let db = ((MIN_EQ_DB as f32) + f * ((MAX_EQ_DB - MIN_EQ_DB) as f32))
                    .round() as i8;
                let db = db.clamp(MIN_EQ_DB, MAX_EQ_DB);
                let slot = match kind {
                    SliderKind::EqBass => &mut self.cfg.eq_bass_db,
                    SliderKind::EqMid => &mut self.cfg.eq_mid_db,
                    _ => &mut self.cfg.eq_treble_db,
                };
                if *slot != db {
                    *slot = db;
                    true
                } else {
                    false
                }
            }
            SliderKind::LoudMax | SliderKind::LoudOtt | SliderKind::LoudSat => {
                let (l, r) = (106, 252);
                let f = (lx.clamp(l, r) - l) as f32 / (r - l) as f32;
                let pct = ((f * 100.0 / 5.0).round() as u8 * 5).min(100);
                let mut changed = false;
                if pct > 0 && !self.cfg.loudmic_enabled {
                    self.cfg.loudmic_enabled = true;
                    changed = true;
                }
                match kind {
                    SliderKind::LoudMax => {
                        if pct > 0 && !self.cfg.loud_maximizer {
                            self.cfg.loud_maximizer = true;
                            changed = true;
                        }
                        if self.cfg.loud_max_amount != pct {
                            self.cfg.loud_max_amount = pct;
                            changed = true;
                        }
                    }
                    SliderKind::LoudOtt => {
                        if pct > 0 && !self.cfg.loud_ott {
                            self.cfg.loud_ott = true;
                            changed = true;
                        }
                        if self.cfg.loud_ott_amount != pct {
                            self.cfg.loud_ott_amount = pct;
                            changed = true;
                        }
                    }
                    _ => {
                        if pct > 0 && !self.cfg.loud_saturator {
                            self.cfg.loud_saturator = true;
                            changed = true;
                        }
                        if self.cfg.loud_sat_drive != pct {
                            self.cfg.loud_sat_drive = pct;
                            changed = true;
                        }
                    }
                }
                changed
            }
            SliderKind::LoudPresence | SliderKind::LoudMid => {
                let (l, r) = (106, 252);
                let f = (lx.clamp(l, r) - l) as f32 / (r - l) as f32;
                let max_v = if kind == SliderKind::LoudPresence {
                    MAX_PRESENCE_DB
                } else {
                    MAX_MID_BOOST_DB
                };
                let db = (f * (max_v as f32)).round() as u8;
                let db = db.min(max_v);
                let mut changed = false;
                if db > 0 && !self.cfg.loudmic_enabled {
                    self.cfg.loudmic_enabled = true;
                    changed = true;
                }
                if kind == SliderKind::LoudPresence {
                    if db > 0 && !self.cfg.loud_presence {
                        self.cfg.loud_presence = true;
                        changed = true;
                    }
                    if self.cfg.loud_presence_db != db {
                        self.cfg.loud_presence_db = db;
                        changed = true;
                    }
                } else {
                    if db > 0 && !self.cfg.loud_mid_boost {
                        self.cfg.loud_mid_boost = true;
                        changed = true;
                    }
                    if self.cfg.loud_mid_boost_db != db {
                        self.cfg.loud_mid_boost_db = db;
                        changed = true;
                    }
                }
                changed
            }
        };

        if changed {
            if persist {
                self.commit_config();
            } else {
                self.slider_dirty = true;
                crate::apply_dsp_live(&self.cfg);
            }
            unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
        }
    }

    fn reset_slider(&mut self, kind: SliderKind) {
        match kind {
            SliderKind::Gain => self.cfg.gain_db = 0,
            SliderKind::Width => self.cfg.stereo_width = 100,
            SliderKind::Balance => self.cfg.balance = 0,
            SliderKind::EqBass => self.cfg.eq_bass_db = 0,
            SliderKind::EqMid => self.cfg.eq_mid_db = 0,
            SliderKind::EqTreble => self.cfg.eq_treble_db = 0,
            SliderKind::LoudMax => self.cfg.loud_max_amount = 65,
            SliderKind::LoudOtt => self.cfg.loud_ott_amount = 50,
            SliderKind::LoudPresence => self.cfg.loud_presence_db = 5,
            SliderKind::LoudSat => self.cfg.loud_sat_drive = 35,
            SliderKind::LoudMid => self.cfg.loud_mid_boost_db = 3,
        }
        self.commit_config();
        unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
    }

    fn adjust_gain_by(&mut self, delta: i16) {
        let next = (self.cfg.gain_db + delta).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
        if next != self.cfg.gain_db {
            self.cfg.gain_db = next;
            self.commit_config();
            unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
        }
    }

    unsafe fn set_telemetry_rate(&mut self, fast: bool) {
        if self.telemetry_fast != fast {
            self.telemetry_fast = fast;
            unsafe {
                SetTimer(
                    self.hwnd,
                    TIMER_TELEMETRY,
                    if fast { 22 } else { 400 },
                    core::ptr::null(),
                );
            }
        }
    }

    unsafe fn sync_with_owner(&mut self, force_reposition: bool) {
        if self.owner.is_null() || unsafe { IsWindow(self.owner) } == FALSE {
            self.owner = unsafe { find_main_phoenix_window(self.hwnd) };
            if !self.owner.is_null() {
                unsafe {
                    SetWindowLongPtrW(self.hwnd, GWLP_HWNDPARENT, self.owner as isize);
                }
            }
        }

        let owner_ok = !self.owner.is_null()
            && unsafe { IsWindowVisible(self.owner) } != FALSE
            && unsafe { IsIconic(self.owner) } == FALSE;

        if !owner_ok || self.user_hidden {
            if self.shown {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.shown = false;
                unsafe { self.set_telemetry_rate(false) };
            }
            return;
        }

        let owner_dpi = unsafe { get_window_dpi(self.owner) };
        let mut dpi_changed = false;
        if owner_dpi != self.dpi {
            self.dpi = owner_dpi;
            unsafe {
                self.fonts.destroy();
                self.fonts = Fonts::create(owner_dpi);
            }
            dpi_changed = true;
        }

        if self.dragging_window && !force_reposition && !dpi_changed {
            return;
        }

        let mut cr = RECT::default();
        if unsafe { GetClientRect(self.owner, &mut cr) } == FALSE {
            return;
        }
        let client_w = cr.right - cr.left;
        let client_h = cr.bottom - cr.top;
        if client_w < 200 || client_h < 120 {
            if self.shown {
                unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                self.shown = false;
            }
            return;
        }

        let mut tl = POINT { x: 0, y: 0 };
        let mut bl = POINT { x: 0, y: client_h };
        unsafe {
            ClientToScreen(self.owner, &mut tl);
            ClientToScreen(self.owner, &mut bl);
        }

        let (win_w, win_h) = self.desired_size();
        let margin = self.s(6);

        let raw_x = bl.x + self.s(self.cfg.ui_offset_x);
        let raw_y = bl.y - win_h - self.s(self.cfg.ui_offset_y);

        let min_x = tl.x + margin;
        let max_x = (tl.x + client_w - win_w - margin).max(min_x);
        let min_y = tl.y + margin;
        let max_y = (tl.y + client_h - win_h - margin).max(min_y);

        let x = raw_x.clamp(min_x, max_x);
        let y = raw_y.clamp(min_y, max_y);

        let target = RECT {
            left: x,
            top: y,
            right: x + win_w,
            bottom: y + win_h,
        };

        let rect_changed = target.left != self.last_rect.left
            || target.top != self.last_rect.top
            || target.right != self.last_rect.right
            || target.bottom != self.last_rect.bottom;

        if rect_changed || force_reposition || dpi_changed || !self.shown {
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    core::ptr::null_mut(),
                    x,
                    y,
                    win_w,
                    win_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if !self.shown {
                    ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                    self.shown = true;
                }
                if rect_changed || force_reposition || dpi_changed {
                    InvalidateRect(self.hwnd, core::ptr::null(), FALSE);
                }
            }
            self.last_rect = target;
        }
    }

    unsafe fn update_telemetry(&mut self) {
        let ann_gen = crate::announcement_generation();
        if ann_gen != self.last_ann_gen {
            let was_banner = self.has_bottom_announcement_banner();
            let was_full = self.is_fullscreen_announcement();
            self.announcement = crate::current_announcement();
            self.last_ann_gen = ann_gen;
            let now_banner = self.has_bottom_announcement_banner();
            let now_full = self.is_fullscreen_announcement();
            if now_full {
                self.user_hidden = false;
                self.hover = HitZone::None;
                unsafe { self.sync_with_owner(true) };
            } else if was_banner != now_banner || was_full != now_full {
                self.hover = HitZone::None;
                unsafe { self.sync_with_owner(true) };
            } else if now_banner && self.shown {
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
        }

        if self.update_info.is_none() {
            if let Some(info) = crate::available_update() {
                let is_crit = info.importance == UpdateImportance::Critical;
                self.update_info = Some(info);
                if is_crit || !self.update_dismissed {
                    self.update_screen = true;
                    if is_crit {
                        self.user_hidden = false;
                        self.update_dismissed = false;
                    }
                    if self.cfg.ui_minimized && !self.user_hidden {
                        self.update_auto_expanded = true;
                        unsafe { self.sync_with_owner(true) };
                    } else if is_crit {
                        unsafe { self.sync_with_owner(true) };
                    } else if self.shown {
                        unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                    }
                }
            }
        }

        if !self.shown {
            unsafe { self.set_telemetry_rate(false) };
            return;
        }
        let snap = crate::read_telemetry();
        self.telemetry = snap;

        if snap.encoder_epoch != self.last_encoder_epoch {
            self.last_encoder_epoch = snap.encoder_epoch;
            if self.master_dirty {
                self.master_dirty = false;
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
        }

        let target_l = if snap.active {
            snap.peak_l.clamp(0.0, 1.0).sqrt()
        } else {
            0.0
        };
        let target_r = if snap.active {
            snap.peak_r.clamp(0.0, 1.0).sqrt()
        } else {
            0.0
        };

        let next_l = if target_l > self.meter_l {
            self.meter_l + (target_l - self.meter_l) * 0.65
        } else {
            self.meter_l * 0.88
        };
        let next_r = if target_r > self.meter_r {
            self.meter_r + (target_r - self.meter_r) * 0.65
        } else {
            self.meter_r * 0.88
        };
        let next_hl = if next_l >= self.peak_hold_l {
            next_l
        } else {
            (self.peak_hold_l - 0.006).max(0.0)
        };
        let next_hr = if next_r >= self.peak_hold_r {
            next_r
        } else {
            (self.peak_hold_r - 0.006).max(0.0)
        };
        let next_corr = if snap.active {
            self.smooth_corr * 0.82 + snap.correlation * 0.18
        } else {
            self.smooth_corr * 0.88
        };

        let (u_chk, u_dl, u_stg, u_inst, u_fail, upd_msg) = crate::update_status_snapshot();
        let upd_flags = (u_chk, u_dl, u_stg, u_inst, u_fail);
        let upd_changed = upd_msg != self.last_upd_msg || upd_flags != self.last_upd_flags;

        let toast_expired = !self.toast_text.is_empty()
            && unsafe { GetTickCount64() } >= self.toast_until_tick;
        if toast_expired {
            self.toast_text.clear();
        }

        let next_vu_l = self.vu_l + (next_l - self.vu_l) * 0.22;
        let next_vu_r = self.vu_r + (next_r - self.vu_r) * 0.22;
        let meter_changed = (next_l - self.meter_l).abs() > 0.004
            || (next_r - self.meter_r).abs() > 0.004
            || (next_vu_l - self.vu_l).abs() > 0.002
            || (next_vu_r - self.vu_r).abs() > 0.002
            || (next_hl - self.peak_hold_l).abs() > 0.004
            || (next_hr - self.peak_hold_r).abs() > 0.004
            || (next_corr - self.smooth_corr).abs() > 0.01;
        let state_changed = snap.active != self.last_active
            || snap.clipping != self.last_clipping
            || snap.gate_closed != self.last_gate_closed
            || snap.true_stereo != self.last_true_stereo
            || snap.bitrate_kbps != self.last_bitrate_kbps
            || snap.hooks_active != self.last_hooks_active
            || snap.waiting_media != self.last_waiting_media
            || snap.wasapi != self.last_wasapi
            || upd_changed
            || toast_expired;

        self.meter_l = if next_l < 0.004 { 0.0 } else { next_l };
        self.meter_r = if next_r < 0.004 { 0.0 } else { next_r };
        self.vu_l = if next_vu_l < 0.003 { 0.0 } else { next_vu_l };
        self.vu_r = if next_vu_r < 0.003 { 0.0 } else { next_vu_r };
        self.peak_hold_l = if next_hl < 0.004 { 0.0 } else { next_hl };
        self.peak_hold_r = if next_hr < 0.004 { 0.0 } else { next_hr };
        self.smooth_corr = if next_corr.abs() < 0.005 { 0.0 } else { next_corr };
        self.last_active = snap.active;
        self.last_clipping = snap.clipping;
        self.last_gate_closed = snap.gate_closed;
        self.last_true_stereo = snap.true_stereo;
        self.last_bitrate_kbps = snap.bitrate_kbps;
        self.last_hooks_active = snap.hooks_active;
        self.last_waiting_media = snap.waiting_media;
        self.last_wasapi = snap.wasapi;
        self.last_upd_msg = upd_msg;
        self.last_upd_flags = upd_flags;

        let need_fast = snap.active
            || self.meter_l > 0.0
            || self.meter_r > 0.0
            || self.vu_l > 0.0
            || self.vu_r > 0.0
            || self.peak_hold_l > 0.0
            || self.peak_hold_r > 0.0;
        unsafe { self.set_telemetry_rate(need_fast) };

        if meter_changed || state_changed {
            unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
        }
    }

    unsafe fn handle_hotkey(&mut self, id: i32) {
        if id == HOTKEY_TOGGLE_UI {
            if self.is_locked_fullscreen_announcement() {
                return;
            }
            self.user_hidden = !self.user_hidden;
            unsafe { self.sync_with_owner(true) };
        }
    }

    unsafe fn handle_click(&mut self, zone: HitZone) {
        match zone {
            HitZone::PillBody => {
                self.cfg.ui_minimized = false;
                self.update_auto_expanded = false;
                self.commit_config();
                unsafe { self.sync_with_owner(true) };
            }
            HitZone::HeaderThemeCycle => {
                let next = self.cfg.ui_theme.next();
                unsafe { self.apply_theme(next) };
            }
            HitZone::ThemeBtn(idx) => {
                if let Some(&theme) = UiTheme::ALL.get(idx) {
                    unsafe { self.apply_theme(theme) };
                }
            }
            HitZone::BtnMinimize => {
                if self.is_critical_update() || self.is_fullscreen_announcement() {
                    return;
                }
                self.cfg.ui_minimized = true;
                self.update_auto_expanded = false;
                self.hover = HitZone::None;
                self.commit_config();
                unsafe { self.sync_with_owner(true) };
            }
            HitZone::BtnHide => {
                if self.is_locked_fullscreen_announcement() {
                    return;
                }
                self.user_hidden = true;
                self.hover = HitZone::None;
                if self.shown {
                    unsafe { ShowWindow(self.hwnd, SW_HIDE) };
                    self.shown = false;
                }
            }
            HitZone::TabBtn(t) => {
                if self.tab != t {
                    self.tab = t;
                    self.hover = HitZone::None;
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::WasapiStrip | HitZone::OpenSoundBtn => {
                open_sound_recording_settings();
                self.show_toast("Opened Windows Sound -> Recording");
            }
            HitZone::WasapiRecheck => {
                wasapi::trigger_probe_async();
                self.show_toast("Rechecking Windows capture device...");
            }
            HitZone::MasterToggle => {
                self.cfg.enabled = !self.cfg.enabled;
                self.master_dirty = true;
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::ProfileBtn(idx) => {
                if let Some(&prof) = AudioProfile::ALL.get(idx) {
                    prof.apply_to(&mut self.cfg);
                    self.commit_config();
                    self.show_toast(format!("Profile: {}", prof.label()));
                }
            }
            HitZone::GainPreset(idx) => {
                if let Some(&db) = GAIN_PRESETS.get(idx) {
                    self.cfg.gain_db = db;
                    self.commit_config();
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::LoudMicToggle => {
                self.cfg.loudmic_enabled = !self.cfg.loudmic_enabled;
                self.commit_config();
                self.show_toast(if self.cfg.loudmic_enabled {
                    "LOUD Engine: ON"
                } else {
                    "LOUD Engine: OFF"
                });
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::LoudMicProfileBtn(idx) => {
                if let Some(&prof) = LoudMicProfile::ALL.get(idx) {
                    prof.apply_to(&mut self.cfg);
                    self.commit_config();
                    self.show_toast(format!("LoudMic Profile: {}", prof.label()));
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::LoudMaxToggle => {
                self.cfg.loud_maximizer = !self.cfg.loud_maximizer;
                if self.cfg.loud_maximizer {
                    self.cfg.loudmic_enabled = true;
                }
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::LoudOttToggle => {
                self.cfg.loud_ott = !self.cfg.loud_ott;
                if self.cfg.loud_ott {
                    self.cfg.loudmic_enabled = true;
                }
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::LoudPresToggle => {
                self.cfg.loud_presence = !self.cfg.loud_presence;
                if self.cfg.loud_presence {
                    self.cfg.loudmic_enabled = true;
                }
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::LoudSatToggle => {
                self.cfg.loud_saturator = !self.cfg.loud_saturator;
                if self.cfg.loud_saturator {
                    self.cfg.loudmic_enabled = true;
                }
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::LoudMidToggle => {
                self.cfg.loud_mid_boost = !self.cfg.loud_mid_boost;
                if self.cfg.loud_mid_boost {
                    self.cfg.loudmic_enabled = true;
                }
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::LoudRawApmToggle => {
                self.cfg.loud_raw_apm = !self.cfg.loud_raw_apm;
                self.commit_config();
                self.show_toast(if self.cfg.loud_raw_apm {
                    "Raw Pre-APM Bypass: ON (stops Discord AGC ducking)"
                } else {
                    "Raw Pre-APM Bypass: OFF"
                });
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::LoudGatePreset(idx) => {
                if let Some(&mult) = GATE_BOOST_PRESETS.get(idx) {
                    self.cfg.gate_boost_x = mult;
                    self.commit_config();
                    if mult <= 1 {
                        self.show_toast("Gate Boost: 1x (Standard)");
                    } else {
                        self.show_toast(format!(
                            "Gate Boost: {mult}x (Raw unclamped Opus overdrive)"
                        ));
                    }
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::HardClipToggle => {
                self.cfg.hard_clip = !self.cfg.hard_clip;
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::SoftLimBtn => {
                if self.cfg.hard_clip {
                    self.cfg.hard_clip = false;
                    self.commit_config();
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::HardLimBtn => {
                if !self.cfg.hard_clip {
                    self.cfg.hard_clip = true;
                    self.commit_config();
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::GainResetBtn => {
                self.reset_slider(SliderKind::Gain);
            }
            HitZone::SwapLrToggle => {
                self.cfg.swap_lr = !self.cfg.swap_lr;
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::HaasPreset(idx) => {
                if let Some(&ms) = HAAS_PRESETS.get(idx) {
                    self.cfg.haas_ms = ms;
                    self.commit_config();
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::EqResetBtn => {
                self.cfg.eq_bass_db = 0;
                self.cfg.eq_mid_db = 0;
                self.cfg.eq_treble_db = 0;
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::HpfToggle => {
                self.cfg.hpf_enabled = !self.cfg.hpf_enabled;
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::CompToggle => {
                self.cfg.compressor = !self.cfg.compressor;
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::GatePreset(idx) => {
                if let Some(&db) = GATE_PRESETS.get(idx) {
                    self.cfg.gate_db = db;
                    self.commit_config();
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::BitratePreset(idx) => {
                if let Some(&kbps) = BITRATE_PRESETS.get(idx) {
                    self.cfg.bitrate_kbps = kbps;
                    self.commit_config();
                    if kbps == 0 {
                        self.show_toast("Voice Bitrate: Auto (follows Discord slider)");
                    } else {
                        self.show_toast(format!(
                            "Voice Bitrate: {kbps} kbps (~{}k wire, live)",
                            kbps + 25
                        ));
                    }
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::CodecToggle(idx) => {
                match idx {
                    0 => self.cfg.cbr = !self.cfg.cbr,
                    1 => self.cfg.force_celt = !self.cfg.force_celt,
                    2 => self.cfg.music_signal = !self.cfg.music_signal,
                    3 => self.cfg.fullband = !self.cfg.fullband,
                    4 => self.cfg.disable_dtx = !self.cfg.disable_dtx,
                    5 => {
                        let is_max = self.cfg.complexity == 10 && self.cfg.lsb_depth == 24;
                        if is_max {
                            self.cfg.complexity = 8;
                            self.cfg.lsb_depth = 24;
                        } else {
                            self.cfg.complexity = 10;
                            self.cfg.lsb_depth = 24;
                        }
                    }
                    6 => self.cfg.apm_stereo_guard = !self.cfg.apm_stereo_guard,
                    7 => self.cfg.mic_test_stereo = !self.cfg.mic_test_stereo,
                    8 => {
                        self.cfg.voice_msg_stereo = !self.cfg.voice_msg_stereo;
                        if self.cfg.voice_msg_stereo {
                            self.show_toast(format!(
                                "Voice Msg Stereo: {} kbps (right-click for bitrate)",
                                self.cfg.voice_msg_bitrate_kbps
                            ));
                        }
                    }
                    _ => return,
                }
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::CheckUpdateBtn => {
                crate::trigger_update_check_async();
                self.show_toast("Checking GitHub for updates...");
            }
            HitZone::UpdateInstallBtn => {
                crate::trigger_one_click_update();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::UpdateOpenBtn => {
                if let Some(ref info) = self.update_info {
                    open_url_in_browser(&info.release_url);
                }
            }
            HitZone::UpdateDismissBtn => {
                if self.is_critical_update() {
                    return;
                }
                self.update_screen = false;
                self.update_dismissed = true;
                self.update_auto_expanded = false;
                self.hover = HitZone::None;
                unsafe { self.sync_with_owner(true) };
            }
            HitZone::UpdateHeaderPill => {
                if self.update_info.is_some() {
                    self.update_screen = true;
                    self.hover = HitZone::None;
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::CreditsLink => {
                open_url_in_browser("https://github.com/99f9");
            }
            HitZone::AnnouncementAction => {
                if let Some(url) = self.visible_announcement().and_then(|a| a.url.clone()) {
                    open_url_in_browser(&url);
                    self.show_toast("Opening announcement link...");
                }
            }
            HitZone::AnnouncementDismiss => {
                if let Some(id) = self
                    .visible_announcement()
                    .filter(|a| a.dismissible)
                    .map(|a| a.id.clone())
                {
                    self.cfg.dismissed_announcement_id = id;
                    self.hover = HitZone::None;
                    self.commit_config();
                    unsafe { self.sync_with_owner(true) };
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Painting (Tokyo Night zero-alloc double-buffered GDI)
    // -----------------------------------------------------------------------

    unsafe fn paint(&mut self, hdc_screen: HDC) {
        let mut cr = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut cr) };
        let w = (cr.right - cr.left).max(1);
        let h = (cr.bottom - cr.top).max(1);

        let mem_dc = unsafe { self.backbuf.ensure(hdc_screen, w, h) };
        unsafe { gp_cache_flush() };

        if self.is_minimized() {
            unsafe { self.paint_pill(mem_dc, w, h) };
        } else if (self.update_screen || self.is_critical_update()) && self.update_info.is_some() {
            unsafe { self.paint_update_screen(mem_dc, w, h) };
        } else if self.is_fullscreen_announcement() {
            unsafe { self.paint_announcement_screen(mem_dc, w, h) };
        } else {
            unsafe { self.paint_panel(mem_dc, w, h) };
        }

        unsafe {
            gp_cache_flush();
            BitBlt(hdc_screen, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
        }
    }

    fn status_info(&self) -> (COLORREF, &'static str) {
        let p = self.pal();
        if self.telemetry.hook_conflict {
            (p.rose, "CONFLICT")
        } else if self.telemetry.waiting_media {
            (p.purple, "WAITING")
        } else if self.telemetry.hooks_active > 0
            && self.telemetry.hooks_active < self.telemetry.hooks_total
        {
            (p.gold, "PARTIAL")
        } else if !self.cfg.enabled {
            (p.muted, "DISABLED")
        } else if !self.telemetry.active {
            (p.sky, "STANDBY")
        } else if self.telemetry.true_stereo {
            (p.lime, "TRUE STEREO")
        } else {
            (p.gold, "DUAL-MONO")
        }
    }

    unsafe fn paint_pill(&self, dc: HDC, w: i32, h: i32) {
        let p = self.pal();
        let hovered = self.hover == HitZone::PillBody;
        let has_update = self.update_info.is_some() && !self.update_dismissed;
        let (base_dot, _) = self.status_info();
        let dot_col = if has_update { p.rose } else { base_dot };

        unsafe {
            fill_rect(dc, 0, 0, w, h, if hovered { p.hover } else { p.surface });
            if self.cfg.ui_theme == UiTheme::FieldOled {
                fill_rect(dc, 0, 0, w, self.s(2).max(2), p.sky);
            } else if self.cfg.ui_theme == UiTheme::DacOled {
                fill_rect(dc, 0, 0, w, self.s(1).max(1), rgb(0x30, 0x33, 0x40));
            }
            let border = if hovered {
                p.sky
            } else if has_update {
                p.rose
            } else {
                p.border
            };
            stroke_rect(dc, 0, 0, w - 1, h - 1, border);
        }

        let dot_d = self.s(7);
        let dot_x = self.s(11);
        let dot_y = (h - dot_d) / 2;
        unsafe { fill_circle(dc, dot_x, dot_y, dot_d, dot_col) };

        let label = if let Some(ref info) =
            self.update_info.as_ref().filter(|_| !self.update_dismissed)
        {
            format!("UPDATE · {}", info.latest_version)
        } else if !self.cfg.enabled {
            "STEREO · OFF".to_string()
        } else if self.cfg.gain_db != 0 {
            format!("STEREO · {:+}dB", self.cfg.gain_db)
        } else if self.telemetry.active && self.telemetry.bitrate_kbps > 0 {
            format!("STEREO · {}k", self.telemetry.bitrate_kbps)
        } else if self.cfg.bitrate_kbps == 0 {
            "STEREO · AUTO".to_string()
        } else {
            format!("STEREO · {}k", self.cfg.bitrate_kbps)
        };
        unsafe {
            draw_text(
                dc,
                &label,
                self.s(24),
                0,
                self.s(134),
                h,
                self.fonts.bold,
                if has_update {
                    p.rose
                } else if self.cfg.enabled {
                    p.bright
                } else {
                    p.muted
                },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        let mx = self.s(136);
        let mw = self.s(24);
        let mh = self.s(4).max(3);
        let y_l = h / 2 - mh - 1;
        let y_r = h / 2 + 1;
        unsafe {
            self.paint_bar(dc, mx, y_l, mw, mh, self.meter_l, 0.0, p.lime);
            self.paint_bar(dc, mx, y_r, mw, mh, self.meter_r, 0.0, p.sky);
            draw_text(
                dc,
                "▴",
                self.s(164),
                0,
                w - self.s(4),
                h,
                self.fonts.bold,
                if hovered { p.bright } else { p.muted },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_update_screen(&self, dc: HDC, w: i32, h: i32) {
        let Some(ref info) = self.update_info else {
            return;
        };
        let p = self.pal();
        let is_critical = info.importance == UpdateImportance::Critical;
        let accent = if is_critical { p.rose } else { p.sky };
        let (_, downloading, staged, installed, failed, status_msg) = crate::update_status_snapshot();

        unsafe {
            fill_rect(dc, 0, 0, w, h, p.bg);
            fill_rect(dc, 0, 0, w, self.s(40), p.hdr_bg);
            if is_critical {
                fill_rect(dc, 0, 0, w, self.s(2).max(2), p.rose);
            }
            fill_rect(dc, 0, self.s(39), w, self.s(40), p.border);
            stroke_rect(
                dc,
                0,
                0,
                w - 1,
                h - 1,
                if is_critical { p.rose } else { p.border },
            );

            fill_circle(dc, self.s(14), self.s(17), self.s(7), accent);
            draw_text(
                dc,
                "Phoenix Stereo",
                self.s(28),
                self.s(2),
                self.s(154),
                self.s(40),
                self.fonts.title,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let badge_txt = if is_critical { "CRITICAL" } else { "RECOMMENDED" };
            fill_round_rect(
                dc,
                self.s(154),
                self.s(11),
                self.s(252),
                self.s(30),
                self.s(p.btn_r),
                p.inset,
                accent,
            );
            draw_text(
                dc,
                badge_txt,
                self.s(154),
                self.s(11),
                self.s(252),
                self.s(30),
                self.fonts.mono_tiny,
                accent,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            if !is_critical {
                let min_bg = if self.hover == HitZone::BtnMinimize {
                    p.hover
                } else {
                    p.hdr_bg
                };
                fill_round_rect(
                    dc,
                    self.s(258),
                    self.s(9),
                    self.s(282),
                    self.s(33),
                    self.s(p.btn_r),
                    min_bg,
                    min_bg,
                );
                draw_text(
                    dc,
                    "─",
                    self.s(258),
                    self.s(9),
                    self.s(282),
                    self.s(33),
                    self.fonts.bold,
                    p.bright,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            let hide_bg = if self.hover == HitZone::BtnHide {
                p.rose
            } else {
                p.hdr_bg
            };
            fill_round_rect(
                dc,
                self.s(286),
                self.s(9),
                self.s(310),
                self.s(33),
                self.s(p.btn_r),
                hide_bg,
                hide_bg,
            );
            draw_text(
                dc,
                "×",
                self.s(286),
                self.s(8),
                self.s(310),
                self.s(33),
                self.fonts.title,
                p.bright,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // Hero badge & title
        unsafe {
            fill_round_rect(
                dc,
                self.s(139),
                self.s(50),
                self.s(181),
                self.s(92),
                self.s(21),
                p.surface,
                if is_critical { p.rose } else { p.sky },
            );
            draw_text(
                dc,
                if is_critical { "!" } else { "↑" },
                self.s(139),
                self.s(48),
                self.s(181),
                self.s(92),
                self.fonts.ver,
                accent,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                if is_critical {
                    "CRITICAL UPDATE"
                } else {
                    "UPDATE AVAILABLE"
                },
                self.s(16),
                self.s(98),
                self.s(304),
                self.s(120),
                self.fonts.hero,
                if is_critical { p.rose } else { p.bright },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "github.com/99f9/PhoenixStereo",
                self.s(16),
                self.s(120),
                self.s(304),
                self.s(136),
                self.fonts.small,
                p.muted,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // Version comparison card
        unsafe {
            fill_round_rect(
                dc,
                self.s(22),
                self.s(144),
                self.s(298),
                self.s(224),
                self.s(p.card_r),
                p.surface,
                p.border,
            );
            fill_round_rect(
                dc,
                self.s(34),
                self.s(154),
                self.s(140),
                self.s(214),
                self.s(p.btn_r),
                p.inset,
                p.border,
            );
            draw_text(
                dc,
                "INSTALLED",
                self.s(34),
                self.s(159),
                self.s(140),
                self.s(175),
                self.fonts.mono_tiny,
                p.muted,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &info.current_version,
                self.s(34),
                self.s(175),
                self.s(140),
                self.s(209),
                self.fonts.ver,
                p.text,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "→",
                self.s(140),
                self.s(154),
                self.s(180),
                self.s(214),
                self.fonts.hero,
                accent,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let latest_col = if is_critical { p.rose } else { p.lime };
            fill_round_rect(
                dc,
                self.s(180),
                self.s(154),
                self.s(286),
                self.s(214),
                self.s(p.btn_r),
                p.inset,
                latest_col,
            );
            draw_text(
                dc,
                if is_critical { "REQUIRED" } else { "LATEST" },
                self.s(180),
                self.s(159),
                self.s(286),
                self.s(175),
                self.fonts.mono_tiny,
                latest_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &info.latest_version,
                self.s(180),
                self.s(175),
                self.s(286),
                self.s(209),
                self.fonts.ver,
                latest_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // Release message card
        unsafe {
            if let Some(ref msg) = info.message {
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(232),
                    self.s(298),
                    self.s(284),
                    self.s(p.card_r),
                    p.inset,
                    if is_critical { p.rose } else { p.sky },
                );
                fill_rect(
                    dc,
                    self.s(23),
                    self.s(237),
                    self.s(26).max(self.s(23) + 3),
                    self.s(279),
                    accent,
                );
                draw_text(
                    dc,
                    if is_critical {
                        "REQUIRED NOTICE"
                    } else {
                        "WHAT'S NEW"
                    },
                    self.s(34),
                    self.s(236),
                    self.s(290),
                    self.s(249),
                    self.fonts.mono_tiny,
                    accent,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    msg,
                    self.s(34),
                    self.s(250),
                    self.s(290),
                    self.s(280),
                    self.fonts.small,
                    p.bright,
                    DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            } else {
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(240),
                    self.s(298),
                    self.s(276),
                    self.s(p.card_r),
                    p.inset,
                    if is_critical { p.rose } else { p.border },
                );
                draw_text(
                    dc,
                    if is_critical {
                        "This version is outdated and must be updated"
                    } else {
                        "Recommended fixes & optimizations available"
                    },
                    self.s(28),
                    self.s(240),
                    self.s(292),
                    self.s(276),
                    self.fonts.small,
                    if is_critical { p.bright } else { p.muted },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // Primary CTA: 1-Click Download & Install (y = 294..336)
        let inst_hov = self.hover == HitZone::UpdateInstallBtn;
        let inst_bg = if downloading {
            p.gold
        } else if installed {
            p.lime
        } else if staged {
            if inst_hov { p.sky } else { p.lime }
        } else if is_critical || failed {
            if inst_hov { p.purple } else { p.rose }
        } else if inst_hov {
            p.purple
        } else {
            p.sky
        };
        let inst_lbl = if downloading {
            "Downloading & Installing...".to_string()
        } else if installed {
            format!("✓ Installed {} — Restart Discord", info.latest_version)
        } else if failed {
            format!("Retry 1-Click Update {}", info.latest_version)
        } else if staged {
            format!("Install Staged {}", info.latest_version)
        } else {
            format!("1-Click Download & Install {}", info.latest_version)
        };
        unsafe {
            fill_round_rect(
                dc,
                self.s(22),
                self.s(294),
                self.s(298),
                self.s(336),
                self.s(p.card_r),
                inst_bg,
                inst_bg,
            );
            draw_text(
                dc,
                &inst_lbl,
                self.s(22),
                self.s(294),
                self.s(298),
                self.s(336),
                self.fonts.bold,
                p.on_accent,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // Secondary row: Release Page | Continue (y = 344..378)
        unsafe {
            let open_hov = self.hover == HitZone::UpdateOpenBtn;
            if is_critical {
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(344),
                    self.s(298),
                    self.s(378),
                    self.s(p.card_r),
                    if open_hov { p.hover } else { p.surface },
                    if open_hov { p.sky } else { p.border },
                );
                draw_text(
                    dc,
                    "Open Release on GitHub  ↗",
                    self.s(22),
                    self.s(344),
                    self.s(298),
                    self.s(378),
                    self.fonts.bold,
                    p.bright,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            } else {
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(344),
                    self.s(156),
                    self.s(378),
                    self.s(p.card_r),
                    if open_hov { p.hover } else { p.surface },
                    if open_hov { p.sky } else { p.border },
                );
                draw_text(
                    dc,
                    "Release Page ↗",
                    self.s(22),
                    self.s(344),
                    self.s(156),
                    self.s(378),
                    self.fonts.bold,
                    p.text,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );

                let dis_hov = self.hover == HitZone::UpdateDismissBtn;
                fill_round_rect(
                    dc,
                    self.s(164),
                    self.s(344),
                    self.s(298),
                    self.s(378),
                    self.s(p.card_r),
                    if dis_hov { p.hover } else { p.surface },
                    if dis_hov { p.sky } else { p.border },
                );
                draw_text(
                    dc,
                    "Later",
                    self.s(164),
                    self.s(344),
                    self.s(298),
                    self.s(378),
                    self.fonts.bold,
                    p.bright,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            // Live installer status line
            let note = if !status_msg.is_empty() {
                status_msg.as_str()
            } else if is_critical {
                "Update required to continue using Phoenix Stereo"
            } else {
                "Preserves your phoenix_stereo.ini settings automatically"
            };
            draw_text(
                dc,
                note,
                self.s(16),
                self.s(392),
                self.s(304),
                self.s(426),
                self.fonts.small,
                if installed || staged {
                    p.lime
                } else if failed {
                    p.rose
                } else if downloading {
                    p.sky
                } else if is_critical {
                    p.gold
                } else {
                    p.muted
                },
                DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
            );
        }

        unsafe { self.paint_footer(dc) };
    }

    unsafe fn paint_announcement_screen(&self, dc: HDC, w: i32, h: i32) {
        let Some(ann) = self.visible_announcement() else {
            return;
        };
        let p = self.pal();
        let theme = self.cfg.ui_theme;
        let (accent, cta_ink, badge_lbl, icon_txt, default_title) = match ann.level {
            AnnouncementLevel::Promo => (p.gold, rgb(0x14, 0x11, 0x08), "PROMO", "★", "ANNOUNCEMENT"),
            AnnouncementLevel::Warn => (p.gold, rgb(0x14, 0x11, 0x08), "NOTICE", "!", "IMPORTANT NOTICE"),
            AnnouncementLevel::Critical => (p.rose, COL_WHITE, "CRITICAL", "!", "CRITICAL NOTICE"),
            AnnouncementLevel::Info => (p.sky, p.on_accent, "UPDATE", "i", "ANNOUNCEMENT"),
        };

        unsafe {
            fill_rect(dc, 0, 0, w, h, p.bg);
            if theme.uses_analog_vu() {
                let mut y = 0;
                let step = self.s(4).max(3);
                let line_col = rgb(0x1E, 0x21, 0x27);
                while y < h {
                    fill_rect(dc, 0, y, w, y + 1, line_col);
                    y += step;
                }
            }
            fill_rect(dc, 0, 0, w, self.s(40), p.hdr_bg);
            fill_rect(dc, 0, 0, w, self.s(2).max(2), accent);
            fill_rect(dc, 0, self.s(39), w, self.s(40), p.border);
            stroke_rect(dc, 0, 0, w - 1, h - 1, accent);
            if theme.uses_analog_vu() {
                let ph = self.panel_height();
                self.paint_rack_screw(dc, 7, 7);
                self.paint_rack_screw(dc, PANEL_W - 7, 7);
                self.paint_rack_screw(dc, 7, ph - 7);
                self.paint_rack_screw(dc, PANEL_W - 7, ph - 7);
            }

            // Header (draggable only — no minimize / no close / non-skippable)
            fill_circle(dc, self.s(14), self.s(17), self.s(7), accent);
            draw_text(
                dc,
                "Phoenix Stereo",
                self.s(26),
                self.s(2),
                self.s(186),
                self.s(40),
                if theme == UiTheme::Mana {
                    self.fonts.title
                } else {
                    self.fonts.mono_bold
                },
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let badge_r = if ann.dismissible { 280 } else { 306 };
            let badge_l = if ann.dismissible { 196 } else { 214 };
            fill_round_rect(
                dc,
                self.s(badge_l),
                self.s(11),
                self.s(badge_r),
                self.s(30),
                self.s(p.btn_r),
                mix_color(p.inset, accent, 18, 100),
                accent,
            );
            draw_text(
                dc,
                badge_lbl,
                self.s(badge_l),
                self.s(11),
                self.s(badge_r),
                self.s(30),
                self.fonts.mono_tiny,
                accent,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if ann.dismissible {
                let hide_bg = if self.hover == HitZone::BtnHide {
                    p.rose
                } else {
                    p.hdr_bg
                };
                fill_round_rect(
                    dc,
                    self.s(286),
                    self.s(9),
                    self.s(310),
                    self.s(33),
                    self.s(p.btn_r),
                    hide_bg,
                    hide_bg,
                );
                draw_text(
                    dc,
                    "×",
                    self.s(286),
                    self.s(8),
                    self.s(310),
                    self.s(33),
                    self.fonts.title,
                    p.bright,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            // Hero badge & title (y = 58..158)
            fill_round_rect(
                dc,
                self.s(137),
                self.s(58),
                self.s(183),
                self.s(104),
                self.s(23),
                mix_color(p.surface, accent, 16, 100),
                accent,
            );
            draw_text(
                dc,
                icon_txt,
                self.s(137),
                self.s(56),
                self.s(183),
                self.s(104),
                self.fonts.ver,
                accent,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let title_str = ann.title.as_deref().unwrap_or(default_title);
            draw_text(
                dc,
                title_str,
                self.s(16),
                self.s(114),
                self.s(304),
                self.s(138),
                self.fonts.hero,
                if ann.level == AnnouncementLevel::Critical {
                    p.rose
                } else {
                    p.bright
                },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "LIVE ANNOUNCEMENT",
                self.s(16),
                self.s(139),
                self.s(304),
                self.s(155),
                self.fonts.mono_tiny,
                accent,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Message card (y = 168..318)
            let card_bg = mix_color(p.surface, accent, 8, 100);
            fill_round_rect(
                dc,
                self.s(22),
                self.s(168),
                self.s(298),
                self.s(318),
                self.s(p.card_r),
                card_bg,
                mix_color(p.border, accent, 60, 100),
            );
            fill_round_rect(
                dc,
                self.s(26),
                self.s(178),
                self.s(30),
                self.s(308),
                self.s(2),
                accent,
                accent,
            );
            draw_text(
                dc,
                &ann.text,
                self.s(40),
                self.s(184),
                self.s(286),
                self.s(306),
                self.fonts.reg,
                p.bright,
                DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX,
            );

            // Primary CTA button (y = 336..380) when URL is configured
            if ann.url.is_some() {
                let hov = self.hover == HitZone::AnnouncementAction;
                let btn_bg = if hov {
                    mix_color(accent, COL_WHITE, 22, 100)
                } else {
                    accent
                };
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(336),
                    self.s(298),
                    self.s(380),
                    self.s(p.card_r),
                    btn_bg,
                    btn_bg,
                );
                let cta_lbl = match ann.cta.as_deref() {
                    Some(c) => format!("{c}  ↗"),
                    None => "Open Link  ↗".to_string(),
                };
                draw_text(
                    dc,
                    &cta_lbl,
                    self.s(22),
                    self.s(336),
                    self.s(298),
                    self.s(380),
                    self.fonts.bold,
                    cta_ink,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }

            // Secondary Continue/Dismiss button (y = 388..422) when `dismissible: true`
            if ann.dismissible {
                let dis_hov = self.hover == HitZone::AnnouncementDismiss;
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(388),
                    self.s(298),
                    self.s(422),
                    self.s(p.card_r),
                    if dis_hov { p.hover } else { p.surface },
                    if dis_hov { accent } else { p.border },
                );
                draw_text(
                    dc,
                    "Continue",
                    self.s(22),
                    self.s(388),
                    self.s(298),
                    self.s(422),
                    self.fonts.bold,
                    if dis_hov { p.bright } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            let note_top = if ann.dismissible { 434 } else { 398 };
            draw_text(
                dc,
                "Auto-refreshes every hour · Drag top bar to move",
                self.s(16),
                self.s(note_top),
                self.s(304),
                self.s(note_top + 26),
                self.fonts.small,
                p.muted,
                DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
            );
        }

        unsafe { self.paint_footer(dc) };
    }

    unsafe fn paint_panel(&self, dc: HDC, w: i32, h: i32) {
        let p = self.pal();
        let theme = self.cfg.ui_theme;
        unsafe {
            fill_rect(dc, 0, 0, w, h, p.bg);
            // Subtle brushed-metal horizontal striations for 19" Analog VU Rack themes (04 & 04+Rotary)
            if theme.uses_analog_vu() {
                let mut y = 0;
                let step = self.s(4).max(3);
                let line_col = rgb(0x1E, 0x21, 0x27);
                while y < h {
                    fill_rect(dc, 0, y, w, y + 1, line_col);
                    y += step;
                }
            }
            fill_rect(dc, 0, 0, w, self.s(40), p.hdr_bg);
            if theme == UiTheme::FieldOled {
                fill_rect(dc, 0, 0, w, self.s(2).max(2), p.sky);
            } else if theme == UiTheme::DacOled {
                fill_rect(dc, 0, 0, w, self.s(1).max(1), rgb(0x32, 0x36, 0x42));
            }
            fill_rect(dc, 0, self.s(39), w, self.s(40), p.border);
            stroke_rect(dc, 0, 0, w - 1, h - 1, p.border);
            if theme.uses_analog_vu() {
                let ph = self.panel_height();
                self.paint_rack_screw(dc, 7, 7);
                self.paint_rack_screw(dc, PANEL_W - 7, 7);
                self.paint_rack_screw(dc, 7, ph - 7);
                self.paint_rack_screw(dc, PANEL_W - 7, ph - 7);
            }
        }

        let (dot_col, badge_txt) = self.status_info();

        // Header (y = 0..40)
        unsafe {
            fill_circle(dc, self.s(14), self.s(17), self.s(7), dot_col);
            let title_str = match theme {
                UiTheme::Mana => "Phoenix Stereo",
                UiTheme::FieldOled => "PHX · FIELD",
                UiTheme::AnalogVu => "PHOENIX RACK",
                UiTheme::DacOled => "PHOENIX DAC",
                UiTheme::AnalogRotary => "PHOENIX RACK",
            };
            draw_text(
                dc,
                title_str,
                self.s(26),
                self.s(2),
                self.s(136),
                self.s(40),
                if theme == UiTheme::Mana {
                    self.fonts.title
                } else {
                    self.fonts.mono_bold
                },
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let (pill_col, pill_bg, pill_txt) = if let Some(ref info) = self.update_info {
                let hov_pill = self.hover == HitZone::UpdateHeaderPill;
                (
                    if hov_pill { p.on_accent } else { p.rose },
                    if hov_pill { p.rose } else { p.inset },
                    format!("↑ {}", info.latest_version),
                )
            } else {
                (dot_col, p.inset, badge_txt.to_string())
            };
            let pill_border = if self.update_info.is_some() {
                p.rose
            } else {
                dot_col
            };
            fill_round_rect(
                dc,
                self.s(138),
                self.s(11),
                self.s(224),
                self.s(30),
                self.s(p.btn_r),
                pill_bg,
                pill_border,
            );
            draw_text(
                dc,
                &pill_txt,
                self.s(138),
                self.s(11),
                self.s(224),
                self.s(30),
                self.fonts.mono_tiny,
                pill_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Header quick theme-cycle button (x = 230..254)
            let th_hov = self.hover == HitZone::HeaderThemeCycle;
            let th_bg = if th_hov { p.hover } else { p.inset };
            let th_bdr = if th_hov { p.sky } else { p.border };
            fill_round_rect(
                dc,
                self.s(230),
                self.s(9),
                self.s(254),
                self.s(33),
                self.s(p.btn_r),
                th_bg,
                th_bdr,
            );
            draw_text(
                dc,
                "◐",
                self.s(230),
                self.s(8),
                self.s(254),
                self.s(33),
                self.fonts.bold,
                if th_hov { p.sky } else { p.muted },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let min_bg = if self.hover == HitZone::BtnMinimize {
                p.hover
            } else {
                p.hdr_bg
            };
            let hide_bg = if self.hover == HitZone::BtnHide {
                p.rose
            } else {
                p.hdr_bg
            };
            fill_round_rect(
                dc,
                self.s(258),
                self.s(9),
                self.s(282),
                self.s(33),
                self.s(p.btn_r),
                min_bg,
                if p.keycap_lip { p.border } else { min_bg },
            );
            draw_text(
                dc,
                "─",
                self.s(258),
                self.s(9),
                self.s(282),
                self.s(33),
                self.fonts.bold,
                p.bright,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            fill_round_rect(
                dc,
                self.s(286),
                self.s(9),
                self.s(310),
                self.s(33),
                self.s(p.btn_r),
                hide_bg,
                if p.keycap_lip { p.border } else { hide_bg },
            );
            draw_text(
                dc,
                "×",
                self.s(286),
                self.s(8),
                self.s(310),
                self.s(33),
                self.fonts.title,
                p.bright,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // --- Live Signal Stage (y = 46..132, customized per theme) ---
        unsafe { self.paint_signal_stage(dc) };

        // --- 5-Tab Bar (y = 138..164): Main | DSP | LOUD | Codec | Theme ---
        let tabs = [
            (Tab::Main, "Main", 12, 69),
            (Tab::Dsp, "DSP", 72, 129),
            (Tab::LoudMic, "LOUD", 132, 189),
            (Tab::Codec, "Codec", 192, 249),
            (Tab::Theme, "Theme", 252, 308),
        ];
        for (t, lbl, l, r) in tabs {
            let active = self.tab == t;
            let hov = self.hover == HitZone::TabBtn(t);
            let loud_lit = t == Tab::LoudMic && (self.cfg.loudmic_enabled || self.cfg.gate_boost_x > 1);
            let act_col = if t == Tab::LoudMic { p.rose } else { p.sky };
            let bg = if active {
                act_col
            } else if hov {
                p.hover
            } else {
                p.surface
            };
            let bdr = if active {
                act_col
            } else if loud_lit {
                p.rose
            } else {
                p.border
            };
            unsafe {
                self.paint_btn_box(dc, l, 138, r, 164, bg, bdr, active);
                draw_text(
                    dc,
                    lbl,
                    self.s(l),
                    self.s(138),
                    self.s(r),
                    self.s(164),
                    self.fonts.small,
                    if active {
                        p.on_accent
                    } else if loud_lit {
                        p.rose
                    } else {
                        p.text
                    },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        match self.tab {
            Tab::Main => unsafe { self.paint_tab_main(dc) },
            Tab::Dsp => unsafe { self.paint_tab_dsp(dc) },
            Tab::LoudMic => unsafe { self.paint_tab_loudmic(dc) },
            Tab::Codec => unsafe { self.paint_tab_codec(dc) },
            Tab::Theme => unsafe { self.paint_tab_theme(dc) },
        }

        unsafe { self.paint_footer(dc) };
    }

    unsafe fn paint_btn_box(
        &self,
        dc: HDC,
        l: i32,
        t: i32,
        r: i32,
        b: i32,
        fill: COLORREF,
        border: COLORREF,
        active: bool,
    ) {
        let p = self.pal();
        unsafe {
            fill_round_rect(
                dc,
                self.s(l),
                self.s(t),
                self.s(r),
                self.s(b),
                self.s(p.btn_r),
                fill,
                border,
            );
            // Tactile mechanical keycap bottom lip on Design 02 (Field OLED)
            if p.keycap_lip && !active {
                fill_rect(
                    dc,
                    self.s(l) + 1,
                    self.s(b) - self.s(2).max(2),
                    self.s(r) - 1,
                    self.s(b) - 1,
                    rgb(0x11, 0x11, 0x13),
                );
            }
        }
    }

    unsafe fn paint_rack_screw(&self, dc: HDC, cx_log: i32, cy_log: i32) {
        let cx = self.s(cx_log);
        let cy = self.s(cy_log);
        let r = self.s(3).max(3);
        unsafe {
            fill_circle_stroke(dc, cx - r, cy - r, r * 2, rgb(0x3B, 0x41, 0x4C), rgb(0x10, 0x12, 0x16));
            draw_line(dc, cx - r + 1, cy + 1, cx + r - 1, cy - 1, 1, rgb(0x14, 0x17, 0x1C));
        }
    }

    unsafe fn paint_wasapi_row(&self, dc: HDC, bg_idle: COLORREF) {
        let p = self.pal();
        let w_info = self.telemetry.wasapi;
        let warn = w_info.needs_warning();
        let strip_hov = self.hover == HitZone::WasapiStrip;
        let strip_bg = if warn {
            if strip_hov { p.hover } else { p.inset }
        } else if strip_hov {
            p.hover
        } else {
            bg_idle
        };
        let strip_bdr = if warn { p.gold } else { bg_idle };
        unsafe {
            fill_round_rect(
                dc,
                self.s(18),
                self.s(110),
                self.s(276),
                self.s(128),
                self.s(p.btn_r),
                strip_bg,
                strip_bdr,
            );
            let strip_txt = if let Some(toast) = self.active_toast() {
                if self.cfg.ui_theme.uses_analog_vu() || self.cfg.ui_theme == UiTheme::DacOled {
                    toast.to_string()
                } else if warn {
                    format!("! Win Mic: {} (fix)", w_info.summary())
                } else if w_info.probed {
                    format!("✓ Win Mic: {}", w_info.summary())
                } else {
                    "Checking Windows capture format...".to_string()
                }
            } else if warn {
                format!("! Win Mic: {} (fix)", w_info.summary())
            } else if w_info.probed {
                format!("✓ Win Mic: {}", w_info.summary())
            } else {
                "Checking Windows capture format...".to_string()
            };
            let is_toast_here = self.active_toast().is_some()
                && (self.cfg.ui_theme.uses_analog_vu() || self.cfg.ui_theme == UiTheme::DacOled);
            draw_text(
                dc,
                &strip_txt,
                self.s(23),
                self.s(110),
                self.s(273),
                self.s(128),
                self.fonts.tiny,
                if is_toast_here {
                    p.sky
                } else if warn {
                    p.gold
                } else if w_info.is_stereo_48k() {
                    p.lime
                } else {
                    p.muted
                },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let rec_hov = self.hover == HitZone::WasapiRecheck;
            fill_round_rect(
                dc,
                self.s(279),
                self.s(110),
                self.s(302),
                self.s(128),
                self.s(p.btn_r),
                if rec_hov { p.hover } else { p.inset },
                if rec_hov { p.sky } else { p.border },
            );
            draw_text(
                dc,
                "↻",
                self.s(279),
                self.s(110),
                self.s(302),
                self.s(128),
                self.fonts.bold,
                if rec_hov { p.bright } else { p.muted },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_signal_stage(&self, dc: HDC) {
        let p = self.pal();
        let theme = self.cfg.ui_theme;

        let (codec_line, codec_col) = if let Some(toast) = self.active_toast() {
            (toast.to_string(), p.sky)
        } else if self.telemetry.hook_conflict {
            ("Leetcord already hooked audio (close one)".to_string(), p.rose)
        } else if self.telemetry.waiting_media {
            ("Waiting for Discord voice engine...".to_string(), p.muted)
        } else if self.telemetry.active {
            let toc_st = (self.telemetry.toc & 0x04) != 0;
            let mode = if self.cfg.force_celt { "CELT" } else { "AUTO" };
            let bw = if self.cfg.fullband { "FB" } else { "WB" };
            let ch = if self.telemetry.capture_ch > 0 {
                self.telemetry.capture_ch
            } else if toc_st {
                2
            } else {
                1
            };
            let kbps = self.telemetry.bitrate_kbps;
            let guard_tag = if self.telemetry.apm_restored > 0 {
                " · APM+"
            } else {
                ""
            };
            (
                format!(
                    "{kbps} kbps · 48k · {ch}ch{} · {mode} {bw}{guard_tag}",
                    if toc_st { " ST" } else { " MO" },
                ),
                p.bright,
            )
        } else if self.telemetry.hooks_active > 0 {
            (
                format!(
                    "{}/{} hooks armed · Join a voice channel",
                    self.telemetry.hooks_active, self.telemetry.hooks_total
                ),
                p.muted,
            )
        } else {
            ("Join a voice channel for live stereo meters".to_string(), p.muted)
        };

        let big_kbps = if self.telemetry.active && self.telemetry.bitrate_kbps > 0 {
            format!("{}", self.telemetry.bitrate_kbps)
        } else if self.cfg.bitrate_kbps == 0 {
            format!("{}", self.telemetry.discord_bitrate_kbps)
        } else {
            format!("{}", self.cfg.bitrate_kbps)
        };
        let phase_txt = if self.telemetry.gate_closed {
            "GATE".to_string()
        } else if self.telemetry.clipping {
            if self.cfg.hard_clip { "CLIP" } else { "LIMIT" }.to_string()
        } else if self.telemetry.active {
            format!("{:+.2}", self.smooth_corr)
        } else {
            "0.00".to_string()
        };

        match theme {
            // 02 · Teenage Engineering Field OLED (recessed black OLED + 24-seg LED ladder)
            UiTheme::FieldOled => unsafe {
                let oled_bg = rgb(0x09, 0x09, 0x0B);
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(46),
                    self.s(308),
                    self.s(132),
                    self.s(4),
                    oled_bg,
                    rgb(0x32, 0x32, 0x38),
                );
                if let Some(toast) = self.active_toast() {
                    draw_text(
                        dc,
                        toast,
                        self.s(20),
                        self.s(50),
                        self.s(300),
                        self.s(70),
                        self.fonts.mono_bold,
                        p.sky,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                } else {
                    draw_text(
                        dc,
                        &format!("{big_kbps}k"),
                        self.s(20),
                        self.s(48),
                        self.s(110),
                        self.s(71),
                        self.fonts.ver,
                        p.bright,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    let (st_col, st_lbl) = self.status_info();
                    draw_text(
                        dc,
                        st_lbl,
                        self.s(116),
                        self.s(50),
                        self.s(222),
                        self.s(68),
                        self.fonts.mono_tiny,
                        st_col,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    draw_text(
                        dc,
                        &format!("Φ {phase_txt}"),
                        self.s(224),
                        self.s(50),
                        self.s(300),
                        self.s(68),
                        self.fonts.mono_tiny,
                        p.gold,
                        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
                // 24-segment LED ladder bars for L & R
                draw_text(
                    dc,
                    "L",
                    self.s(20),
                    self.s(73),
                    self.s(32),
                    self.s(86),
                    self.fonts.mono_tiny,
                    p.muted,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_segmented_bar(dc, 34, 76, 264, 7, self.meter_l, self.peak_hold_l);
                draw_text(
                    dc,
                    "R",
                    self.s(20),
                    self.s(87),
                    self.s(32),
                    self.s(100),
                    self.fonts.mono_tiny,
                    p.muted,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_segmented_bar(dc, 34, 90, 264, 7, self.meter_r, self.peak_hold_r);
                fill_rect(dc, self.s(20), self.s(104), self.s(300), self.s(105), rgb(0x22, 0x22, 0x28));
                self.paint_wasapi_row(dc, oled_bg);
            },

            // 04 & 04+Rotary · Twin Warm-Amber Backlit Analog Needle VU Meters
            UiTheme::AnalogVu | UiTheme::AnalogRotary => unsafe {
                self.paint_analog_vu(dc, 12, 46, 156, 106, self.vu_l, self.meter_l, "L");
                self.paint_analog_vu(dc, 164, 46, 308, 106, self.vu_r, self.meter_r, "R");
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(108),
                    self.s(308),
                    self.s(131),
                    self.s(4),
                    p.inset,
                    p.border,
                );
                self.paint_wasapi_row(dc, p.inset);
            },

            // 18 · Hi-Fi Desktop DAC / OLED Monolith
            UiTheme::DacOled => unsafe {
                let oled_bg = rgb(0x05, 0x06, 0x08);
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(46),
                    self.s(308),
                    self.s(132),
                    self.s(9),
                    oled_bg,
                    rgb(0x2C, 0x30, 0x3A),
                );
                draw_text(
                    dc,
                    &big_kbps,
                    self.s(22),
                    self.s(48),
                    self.s(94),
                    self.s(76),
                    self.fonts.ver,
                    p.gold,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    "kbps",
                    self.s(84),
                    self.s(57),
                    self.s(132),
                    self.s(74),
                    self.fonts.mono_tiny,
                    p.muted,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                let (st_col, st_lbl) = self.status_info();
                draw_text(
                    dc,
                    st_lbl,
                    self.s(146),
                    self.s(49),
                    self.s(298),
                    self.s(62),
                    self.fonts.mono_tiny,
                    st_col,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    &format!("48kHz · Φ {phase_txt}"),
                    self.s(146),
                    self.s(62),
                    self.s(298),
                    self.s(75),
                    self.fonts.mono_tiny,
                    p.muted,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    "L",
                    self.s(22),
                    self.s(78),
                    self.s(32),
                    self.s(89),
                    self.fonts.mono_tiny,
                    p.subtle,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_bar(
                    dc,
                    self.s(36),
                    self.s(81),
                    self.s(262),
                    self.s(5),
                    self.meter_l,
                    self.peak_hold_l,
                    p.sky,
                );
                draw_text(
                    dc,
                    "R",
                    self.s(22),
                    self.s(90),
                    self.s(32),
                    self.s(102),
                    self.fonts.mono_tiny,
                    p.subtle,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_bar(
                    dc,
                    self.s(36),
                    self.s(93),
                    self.s(262),
                    self.s(5),
                    self.meter_r,
                    self.peak_hold_r,
                    p.sky,
                );
                self.paint_wasapi_row(dc, oled_bg);
            },

            // 01 · Discord Mana Native (Default)
            UiTheme::Mana => unsafe {
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(46),
                    self.s(308),
                    self.s(132),
                    self.s(p.card_r),
                    p.surface,
                    p.border,
                );
                draw_text(
                    dc,
                    &codec_line,
                    self.s(20),
                    self.s(50),
                    self.s(300),
                    self.s(66),
                    self.fonts.small,
                    codec_col,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    "L",
                    self.s(20),
                    self.s(66),
                    self.s(32),
                    self.s(79),
                    self.fonts.mono_tiny,
                    p.lime,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_bar(
                    dc,
                    self.s(34),
                    self.s(69),
                    self.s(264),
                    self.s(6),
                    self.meter_l,
                    self.peak_hold_l,
                    p.lime,
                );
                draw_text(
                    dc,
                    "R",
                    self.s(20),
                    self.s(79),
                    self.s(32),
                    self.s(92),
                    self.fonts.mono_tiny,
                    p.lime,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_bar(
                    dc,
                    self.s(34),
                    self.s(82),
                    self.s(264),
                    self.s(6),
                    self.meter_r,
                    self.peak_hold_r,
                    p.lime,
                );

                // Stereo Phase Correlation Bar (-1 .. 0 .. +1) at y = 93..107
                draw_text(
                    dc,
                    "Ø",
                    self.s(20),
                    self.s(93),
                    self.s(32),
                    self.s(107),
                    self.fonts.mono_tiny,
                    p.muted,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                let cl = self.s(34);
                let cw = self.s(210);
                let cy = self.s(97);
                let ch = self.s(5).max(4);
                fill_round_rect(dc, cl, cy, cl + cw, cy + ch, ch, p.inset, p.inset);
                let cx = cl + cw / 2;
                fill_rect(dc, cx, cy - 1, cx + self.s(1).max(1), cy + ch + 1, p.border);
                if self.telemetry.active {
                    let norm = ((self.smooth_corr + 1.0) * 0.5).clamp(0.0, 1.0);
                    let mx = cl + ((cw as f32) * norm) as i32;
                    let corr_col = if self.smooth_corr < -0.35 {
                        p.rose
                    } else if self.smooth_corr > 0.96 {
                        p.gold
                    } else {
                        p.lime
                    };
                    let (fl, fr) = if mx >= cx { (cx, mx) } else { (mx, cx) };
                    if fr - fl >= 2 {
                        fill_round_rect(dc, fl, cy, fr, cy + ch, ch, corr_col, corr_col);
                    }
                    fill_rect(
                        dc,
                        mx - self.s(1).max(1),
                        cy - 1,
                        mx + self.s(2).max(2),
                        cy + ch + 1,
                        p.bright,
                    );
                }
                let corr_txt_col = if self.telemetry.gate_closed {
                    p.sky
                } else if self.telemetry.clipping {
                    p.rose
                } else if self.telemetry.active && self.smooth_corr > 0.96 {
                    p.gold
                } else {
                    p.muted
                };
                draw_text(
                    dc,
                    &phase_txt,
                    self.s(248),
                    self.s(92),
                    self.s(300),
                    self.s(107),
                    self.fonts.mono_tiny,
                    corr_txt_col,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_wasapi_row(dc, p.surface);
            },
        }
    }

    unsafe fn paint_segmented_bar(
        &self,
        dc: HDC,
        x_log: i32,
        y_log: i32,
        w_log: i32,
        h_log: i32,
        level: f32,
        peak_hold: f32,
    ) {
        let p = self.pal();
        let segs = 24;
        let gap = 2;
        let seg_w = (w_log - gap * (segs - 1)) / segs;
        let lit = (level.clamp(0.0, 1.0) * segs as f32).round() as i32;
        let pk = (peak_hold.clamp(0.0, 1.0) * (segs - 1) as f32).round() as i32;
        for i in 0..segs {
            let sx = x_log + i * (seg_w + gap);
            let col = if i < lit {
                if i >= 20 {
                    p.sky // TE Orange hot zone
                } else if i >= 15 {
                    p.gold // Yellow
                } else {
                    p.lime // Mint
                }
            } else if peak_hold > 0.04 && i == pk {
                p.bright
            } else {
                rgb(0x1C, 0x1C, 0x20)
            };
            unsafe {
                fill_rect(
                    dc,
                    self.s(sx),
                    self.s(y_log),
                    self.s(sx + seg_w),
                    self.s(y_log + h_log),
                    col,
                );
            }
        }
    }

    unsafe fn paint_analog_vu(
        &self,
        dc: HDC,
        l: i32,
        t: i32,
        r: i32,
        b: i32,
        vu_level: f32,
        raw_peak: f32,
        ch_lbl: &str,
    ) {
        let active_light = self.cfg.enabled;
        let bezel_outer = rgb(0x36, 0x3C, 0x46);
        let bezel_inner = rgb(0x0A, 0x0B, 0x0E);
        let glass_base = if active_light {
            rgb(0x16, 0x11, 0x09)
        } else {
            rgb(0x0E, 0x0F, 0x12)
        };
        let arc_col = if active_light {
            rgb(0xDF, 0xA9, 0x52)
        } else {
            rgb(0x4E, 0x53, 0x5E)
        };
        let tick_dim = if active_light {
            rgb(0x8E, 0x6F, 0x3D)
        } else {
            rgb(0x3A, 0x3E, 0x47)
        };
        let red_col = rgb(0xE8, 0x4A, 0x50);
        let needle_col = if active_light {
            rgb(0xFF, 0xEC, 0xB3)
        } else {
            rgb(0x78, 0x7D, 0x88)
        };

        unsafe {
            // Clean single recessed rounded bezel (no square stroke_rect artifacts!)
            fill_round_rect(
                dc,
                self.s(l),
                self.s(t),
                self.s(r),
                self.s(b),
                self.s(6),
                bezel_inner,
                bezel_outer,
            );
            fill_round_rect(
                dc,
                self.s(l + 2),
                self.s(t + 2),
                self.s(r - 2),
                self.s(b - 2),
                self.s(4),
                glass_base,
                rgb(0x23, 0x1D, 0x14),
            );

            // Strictly clip ALL internal glow, arc, ticks, needle, and pivot hub inside the VU glass
            gp_cache_flush();
            let saved = SaveDC(dc);
            let _ = IntersectClipRect(
                dc,
                self.s(l + 3),
                self.s(t + 3),
                self.s(r - 3),
                self.s(b - 3),
            );

            let w = r - l;
            let cx = (l + r) / 2;

            // Seamless 12-layer warm studio lamp backlight (no concentric banding)
            if active_light {
                for step in 0..12 {
                    let frac = step as f32 / 11.0; // 0 = widest/outermost, 1 = brightest inner core
                    let ew = ((w + 36) as f32 * (1.0 - frac * 0.62)) as i32;
                    let eh = (96.0 * (1.0 - frac * 0.62)) as i32;
                    let ex = cx - ew / 2;
                    let ey = b + 8 - (eh * 7) / 10;
                    let col = if step < 4 {
                        rgb(0xB8, 0x76, 0x22)
                    } else if step < 8 {
                        rgb(0xE0, 0x9C, 0x3A)
                    } else {
                        rgb(0xFF, 0xC8, 0x64)
                    };
                    fill_circle_alpha(dc, self.s(ex), self.s(ey), self.s(ew), self.s(eh), col, 8);
                }
            }
            // Subtle curved glass sheen along upper edge
            fill_circle_alpha(
                dc,
                self.s(l - 10),
                self.s(t - 26),
                self.s(w + 20),
                self.s(38),
                rgb(0xFF, 0xFF, 0xFF),
                10,
            );

            // Wide authentic studio VU geometry: pivot recessed below glass edge, wide 98px span
            let cy = b + 16;
            let rad = 60;
            // Subtle inner guide track arc
            draw_arc_alpha(
                dc,
                self.s(cx),
                self.s(cy),
                self.s(rad - 5),
                -45.0,
                45.0,
                1,
                tick_dim,
                110,
            );
            // Main calibrated scale arc: -45 deg .. +15 deg (amber) + +15 deg .. +45 deg (red overload)
            draw_arc_polyline(
                dc,
                self.s(cx),
                self.s(cy),
                self.s(rad),
                -45.0,
                15.0,
                self.s(2).max(2),
                arc_col,
            );
            draw_arc_polyline(
                dc,
                self.s(cx),
                self.s(cy),
                self.s(rad),
                15.0,
                45.0,
                self.s(2).max(2),
                red_col,
            );

            // Major & minor radial scale ticks around the arc
            let ticks: &[(f32, i32, bool)] = &[
                (-44.0, 6, false), // -20
                (-34.0, 3, false),
                (-24.0, 5, false), // -10
                (-14.0, 3, false),
                (-4.0, 5, false),  // -3
                (5.0, 3, false),
                (15.0, 6, true),   // 0 dB
                (25.0, 3, true),
                (35.0, 4, true),
                (44.0, 6, true),   // +3
            ];
            for &(deg, len, hot) in ticks {
                let rad_a = (deg - 90.0).to_radians();
                let x1 = self.s(cx) + (self.s(rad - len) as f32 * rad_a.cos()).round() as i32;
                let y1 = self.s(cy) + (self.s(rad - len) as f32 * rad_a.sin()).round() as i32;
                let x2 = self.s(cx) + (self.s(rad + 1) as f32 * rad_a.cos()).round() as i32;
                let y2 = self.s(cy) + (self.s(rad + 1) as f32 * rad_a.sin()).round() as i32;
                draw_line(dc, x1, y1, x2, y2, 1, if hot { red_col } else { arc_col });
            }

            // Crisp scale legends aligned right along the wide arc
            let lbl_col = if active_light {
                rgb(0xB8, 0x98, 0x62)
            } else {
                rgb(0x5A, 0x5F, 0x6B)
            };
            draw_text(
                dc,
                "-20",
                self.s(l + 10),
                self.s(t + 20),
                self.s(l + 36),
                self.s(t + 31),
                self.fonts.mono_tiny,
                lbl_col,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "-6",
                self.s(cx - 18),
                self.s(t + 4),
                self.s(cx + 2),
                self.s(t + 15),
                self.fonts.mono_tiny,
                lbl_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "0",
                self.s(cx + 10),
                self.s(t + 5),
                self.s(cx + 26),
                self.s(t + 16),
                self.fonts.mono_tiny,
                red_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "+3",
                self.s(r - 34),
                self.s(t + 20),
                self.s(r - 10),
                self.s(t + 31),
                self.fonts.mono_tiny,
                red_col,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "VU",
                self.s(cx - 14),
                self.s(t + 29),
                self.s(cx + 14),
                self.s(t + 40),
                self.fonts.mono_tiny,
                tick_dim,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Sweeping damped analog needle with subtle cast shadow
            let needle_deg = -44.0 + vu_level.clamp(0.0, 1.0) * 88.0;
            let n_rad = (needle_deg - 90.0).to_radians();
            let tip_r = self.s(rad + 3) as f32;
            let nx = self.s(cx) + (tip_r * n_rad.cos()).round() as i32;
            let ny = self.s(cy) + (tip_r * n_rad.sin()).round() as i32;
            draw_line_alpha_f(
                dc,
                self.s(cx) + self.s(2),
                self.s(cy),
                nx + self.s(2),
                ny + self.s(1),
                (self.s(2) as f32).max(1.8),
                rgb(0x00, 0x00, 0x00),
                105,
            );
            draw_line_alpha_f(
                dc,
                self.s(cx),
                self.s(cy),
                nx,
                ny,
                (self.s(1) as f32 * 1.65).max(1.6),
                needle_col,
                255,
            );

            // Recessed dark bottom pivot shroud (clean semi-circle peeking up inside the bottom edge)
            let shroud_r = self.s(13);
            fill_circle_stroke(
                dc,
                self.s(cx) - shroud_r,
                self.s(b - 4) - shroud_r / 2,
                shroud_r * 2,
                rgb(0x0D, 0x0F, 0x13),
                rgb(0x3D, 0x35, 0x28),
            );

            // Channel tag (bottom-left) & glowing red peak LED (top-right)
            draw_text(
                dc,
                ch_lbl,
                self.s(l + 7),
                self.s(b - 15),
                self.s(l + 21),
                self.s(b - 4),
                self.fonts.mono_tiny,
                arc_col,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let led_on = raw_peak > 0.85 && active_light;
            if led_on {
                fill_circle_alpha(
                    dc,
                    self.s(r - 17),
                    self.s(t + 3),
                    self.s(14),
                    self.s(14),
                    red_col,
                    90,
                );
            }
            fill_circle_stroke(
                dc,
                self.s(r - 13),
                self.s(t + 7),
                self.s(6).max(5),
                if led_on { red_col } else { rgb(0x2E, 0x15, 0x17) },
                bezel_inner,
            );

            gp_cache_flush();
            let _ = RestoreDC(dc, saved);
        }
    }

    unsafe fn paint_rotary_knob(
        &self,
        dc: HDC,
        cx_log: i32,
        cy_log: i32,
        outer_r_log: i32,
        gain_db: i16,
        hovered: bool,
        dragging: bool,
    ) {
        let p = self.pal();
        let cx = self.s(cx_log);
        let cy = self.s(cy_log);
        let outer_r = self.s(outer_r_log);
        let cap_r = self.s(outer_r_log - 14);
        let norm = ((gain_db - MIN_GAIN_DB) as f32 / (MAX_GAIN_DB - MIN_GAIN_DB) as f32).clamp(0.0, 1.0);
        let end_deg = -135.0 + norm * 270.0;
        let arc_col = if gain_db >= 18 { p.rose } else { p.sky };

        unsafe {
            // Outer background track arc (-135..+135 deg)
            draw_arc_polyline(
                dc,
                cx,
                cy,
                outer_r,
                -135.0,
                135.0,
                self.s(4).max(3),
                rgb(0x20, 0x23, 0x2C),
            );
            // Active illuminated LED arc (soft glow halo + crisp foreground arc)
            if norm > 0.01 {
                draw_arc_alpha(
                    dc,
                    cx,
                    cy,
                    outer_r,
                    -135.0,
                    end_deg,
                    self.s(9).max(7),
                    arc_col,
                    52,
                );
                draw_arc_polyline(
                    dc,
                    cx,
                    cy,
                    outer_r,
                    -135.0,
                    end_deg,
                    self.s(4).max(3),
                    arc_col,
                );
            }
            // Subtle outer notch ticks at -12, 0, +12, +30
            for &deg in &[-135.0_f32, -58.0, 19.0, 135.0] {
                let rad = (deg - 90.0).to_radians();
                let x1 = cx + ((outer_r + self.s(3)) as f32 * rad.cos()) as i32;
                let y1 = cy + ((outer_r + self.s(3)) as f32 * rad.sin()) as i32;
                let x2 = cx + ((outer_r + self.s(6)) as f32 * rad.cos()) as i32;
                let y2 = cy + ((outer_r + self.s(6)) as f32 * rad.sin()) as i32;
                draw_line(dc, x1, y1, x2, y2, 1, p.subtle);
            }

            // Brushed metallic rotary dial cap
            let rim_col = if dragging {
                arc_col
            } else if hovered {
                p.bright
            } else {
                rgb(0x48, 0x4E, 0x5B)
            };
            let cap_fill = if self.cfg.ui_theme == UiTheme::AnalogRotary {
                rgb(0x28, 0x2C, 0x35)
            } else {
                rgb(0x18, 0x1A, 0x22)
            };
            fill_circle_stroke(dc, cx - cap_r, cy - cap_r, cap_r * 2, cap_fill, rim_col);
            let inner_r = cap_r - self.s(4).max(3);
            fill_circle_stroke(
                dc,
                cx - inner_r,
                cy - inner_r,
                inner_r * 2,
                rgb(0x12, 0x14, 0x1A),
                rgb(0x28, 0x2C, 0x36),
            );

            // Rotating illuminated indicator line on cap rim
            let pr = (end_deg - 90.0).to_radians();
            let px1 = cx + ((cap_r - self.s(9)) as f32 * pr.cos()) as i32;
            let py1 = cy + ((cap_r - self.s(9)) as f32 * pr.sin()) as i32;
            let px2 = cx + ((cap_r - self.s(2)) as f32 * pr.cos()) as i32;
            let py2 = cy + ((cap_r - self.s(2)) as f32 * pr.sin()) as i32;
            draw_line(dc, px1, py1, px2, py2, self.s(2).max(2), arc_col);

            // Centered dB readout inside knob
            let gtxt = if gain_db > 0 {
                format!("+{gain_db}")
            } else {
                format!("{gain_db}")
            };
            draw_text(
                dc,
                &gtxt,
                cx - inner_r,
                cy - self.s(11),
                cx + inner_r,
                cy + self.s(3),
                self.fonts.mono_bold,
                if gain_db >= 18 { p.rose } else { p.bright },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "dB",
                cx - inner_r,
                cy + self.s(2),
                cx + inner_r,
                cy + self.s(13),
                self.fonts.mono_tiny,
                p.muted,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_bitrate_strip(&self, dc: HDC, top_y: i32, bottom_y: i32, pill_top: i32, pill_bot: i32) {
        let p = self.pal();
        let br_right = if self.cfg.bitrate_kbps == 0 {
            format!("Auto ({}k)", self.telemetry.discord_bitrate_kbps)
        } else {
            format!("{}k (~{}k wire)", self.cfg.bitrate_kbps, self.cfg.bitrate_kbps + 25)
        };
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(top_y),
                self.s(308),
                self.s(bottom_y),
                self.s(p.card_r),
                p.surface,
                p.border,
            );
            draw_text(
                dc,
                "Voice Bitrate",
                self.s(20),
                self.s(top_y + 4),
                self.s(146),
                self.s(top_y + 20),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &br_right,
                self.s(148),
                self.s(top_y + 4),
                self.s(300),
                self.s(top_y + 20),
                self.fonts.mono_tiny,
                p.sky,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let bw = 44;
            let bgap = 4;
            for (i, (&kbps, &lbl)) in BITRATE_PRESETS.iter().zip(BITRATE_LABELS.iter()).enumerate() {
                let bx = 18 + (i as i32) * (bw + bgap);
                let active = self.cfg.bitrate_kbps == kbps;
                let hov = self.hover == HitZone::BitratePreset(i);
                let bg = if active {
                    p.sky
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active || hov { p.sky } else { p.border };
                self.paint_btn_box(dc, bx, pill_top, bx + bw, pill_bot, bg, bdr, active);
                draw_text(
                    dc,
                    lbl,
                    self.s(bx),
                    self.s(pill_top),
                    self.s(bx + bw),
                    self.s(pill_bot),
                    self.fonts.mono_tiny,
                    if active { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }
    }

    unsafe fn paint_tab_theme(&self, dc: HDC) {
        let p = self.pal();
        let descs = [
            "01 · Native Onyx & Blurple · Horizontal booster",
            "02 · Industrial OLED · 24-segment LED ladder",
            "04 · Brushed rack · Twin analog needle VU meters",
            "18 · Machined DAC OLED · Rotary potentiometer",
            "04+ · Brushed VU Rack · Rotary potentiometer",
        ];

        for (i, (&theme, &desc)) in UiTheme::ALL.iter().zip(descs.iter()).enumerate() {
            let cy = 172 + (i as i32) * 49;
            let active = self.cfg.ui_theme == theme;
            let hov = self.hover == HitZone::ThemeBtn(i);
            let tp = theme_palette(theme);
            let card_bg = if active {
                p.hover
            } else if hov {
                p.hover
            } else {
                p.surface
            };
            let card_bdr = if active {
                p.sky
            } else if hov {
                p.bright
            } else {
                p.border
            };

            unsafe {
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(cy),
                    self.s(308),
                    self.s(cy + 44),
                    self.s(p.card_r),
                    card_bg,
                    card_bdr,
                );

                // Mini live color preview swatch box (x = 20..56, y = cy+7..cy+37)
                fill_round_rect(
                    dc,
                    self.s(20),
                    self.s(cy + 7),
                    self.s(56),
                    self.s(cy + 37),
                    self.s(5),
                    tp.bg,
                    tp.border,
                );
                // Top surface strip + accent dot inside mini preview
                fill_rect(dc, self.s(23), self.s(cy + 11), self.s(53), self.s(cy + 18), tp.surface);
                fill_circle(dc, self.s(25), self.s(cy + 22), self.s(10), tp.sky);
                fill_circle(dc, self.s(39), self.s(cy + 24), self.s(7), tp.lime);

                draw_text(
                    dc,
                    theme.label(),
                    self.s(65),
                    self.s(cy + 6),
                    self.s(236),
                    self.s(cy + 23),
                    self.fonts.bold,
                    if active { p.bright } else { p.text },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    desc,
                    self.s(65),
                    self.s(cy + 23),
                    self.s(298),
                    self.s(cy + 38),
                    self.fonts.tiny,
                    p.muted,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );

                if active {
                    fill_round_rect(
                        dc,
                        self.s(244),
                        self.s(cy + 7),
                        self.s(298),
                        self.s(cy + 22),
                        self.s(4),
                        p.sky,
                        p.sky,
                    );
                    draw_text(
                        dc,
                        "ACTIVE",
                        self.s(244),
                        self.s(cy + 7),
                        self.s(298),
                        self.s(cy + 22),
                        self.fonts.mono_tiny,
                        p.on_accent,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            }
        }

        // Overlay Shortcuts & Tip Card (y = 420..468)
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(420),
                self.s(308),
                self.s(468),
                self.s(p.card_r),
                p.surface,
                p.border,
            );
            draw_text(
                dc,
                "Alt+Shift+S",
                self.s(20),
                self.s(425),
                self.s(110),
                self.s(444),
                self.fonts.mono_tiny,
                p.sky,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "Show / hide overlay anytime",
                self.s(112),
                self.s(425),
                self.s(300),
                self.s(444),
                self.fonts.small,
                p.muted,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "◐ Header",
                self.s(20),
                self.s(445),
                self.s(110),
                self.s(463),
                self.fonts.mono_tiny,
                p.sky,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "Quick-cycle theme (L/R click)",
                self.s(112),
                self.s(445),
                self.s(300),
                self.s(463),
                self.fonts.small,
                p.muted,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_tab_main(&self, dc: HDC) {
        let p = self.pal();
        let detected = AudioProfile::detect(&self.cfg);
        let sub_line = if self.master_dirty {
            "Rejoin voice channel to apply".to_string()
        } else if self.cfg.bitrate_kbps == 0 {
            format!(
                "2ch Auto ({}k) {} pipeline",
                self.telemetry.discord_bitrate_kbps,
                if self.cfg.cbr { "CBR" } else { "CVBR" }
            )
        } else {
            format!(
                "2ch {} kbps {} pipeline",
                self.cfg.bitrate_kbps,
                if self.cfg.cbr { "CBR" } else { "CVBR" }
            )
        };

        if self.cfg.ui_theme.uses_rotary() {
            // --- Master Stereo Card (y = 172..212) ---
            unsafe {
                let m_bg = if self.hover == HitZone::MasterToggle {
                    p.hover
                } else {
                    p.surface
                };
                let m_bdr = if self.cfg.enabled { p.sky } else { p.border };
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(172),
                    self.s(308),
                    self.s(212),
                    self.s(p.card_r),
                    m_bg,
                    m_bdr,
                );
                draw_text(
                    dc,
                    "Stereo Microphone",
                    self.s(22),
                    self.s(176),
                    self.s(244),
                    self.s(193),
                    self.fonts.bold,
                    p.bright,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    &sub_line,
                    self.s(22),
                    self.s(192),
                    self.s(244),
                    self.s(208),
                    self.fonts.small,
                    if self.master_dirty { p.gold } else { p.muted },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_switch(dc, self.s(262), self.s(182), self.cfg.enabled);
            }

            // --- Spacious Interactive Rotary Gain Stage (y = 220..348) ---
            unsafe {
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(220),
                    self.s(308),
                    self.s(348),
                    self.s(p.card_r),
                    p.surface,
                    p.border,
                );
                self.paint_rotary_knob(
                    dc,
                    74,
                    284,
                    44,
                    self.cfg.gain_db,
                    self.hover == HitZone::RotaryGain,
                    self.dragging_rotary,
                );
                draw_text(
                    dc,
                    "PREAMP STAGE",
                    self.s(138),
                    self.s(226),
                    self.s(246),
                    self.s(242),
                    self.fonts.mono_tiny,
                    p.muted,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                if self.telemetry.clipping {
                    fill_round_rect(
                        dc,
                        self.s(252),
                        self.s(226),
                        self.s(299),
                        self.s(242),
                        self.s(4),
                        p.inset,
                        p.rose,
                    );
                    draw_text(
                        dc,
                        if self.cfg.hard_clip { "CLIP" } else { "LIMIT" },
                        self.s(252),
                        self.s(226),
                        self.s(299),
                        self.s(242),
                        self.fonts.mono_tiny,
                        p.rose,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                } else if self.cfg.gain_db != 0 {
                    let rst_hov = self.hover == HitZone::GainResetBtn;
                    self.paint_btn_box(
                        dc,
                        256,
                        226,
                        299,
                        242,
                        if rst_hov { p.hover } else { p.inset },
                        if rst_hov { p.sky } else { p.border },
                        false,
                    );
                    draw_text(
                        dc,
                        "0 dB",
                        self.s(256),
                        self.s(226),
                        self.s(299),
                        self.s(242),
                        self.fonts.mono_tiny,
                        p.text,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }

                // Row 1 (y = 248..274): Limiter segmented hardware switch (SOFT LIM | HARD CLIP)
                let soft_on = !self.cfg.hard_clip;
                let soft_hov = self.hover == HitZone::SoftLimBtn;
                let hard_on = self.cfg.hard_clip;
                let hard_hov = self.hover == HitZone::HardLimBtn;
                self.paint_btn_box(
                    dc,
                    138,
                    248,
                    217,
                    274,
                    if soft_on {
                        p.sky
                    } else if soft_hov {
                        p.hover
                    } else {
                        p.inset
                    },
                    if soft_on { p.sky } else { p.border },
                    soft_on,
                );
                draw_text(
                    dc,
                    "SOFT LIM",
                    self.s(138),
                    self.s(248),
                    self.s(217),
                    self.s(274),
                    self.fonts.mono_tiny,
                    if soft_on { p.on_accent } else { p.muted },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_btn_box(
                    dc,
                    221,
                    248,
                    299,
                    274,
                    if hard_on {
                        p.rose
                    } else if hard_hov {
                        p.hover
                    } else {
                        p.inset
                    },
                    if hard_on { p.rose } else { p.border },
                    hard_on,
                );
                draw_text(
                    dc,
                    "HARD CLIP",
                    self.s(221),
                    self.s(248),
                    self.s(299),
                    self.s(274),
                    self.fonts.mono_tiny,
                    if hard_on { p.on_accent } else { p.muted },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );

                // Row 2 (y = 280..306): Authentic studio preamp switches (HPF 80Hz | COMPRESS)
                let hpf_on = self.cfg.hpf_enabled;
                let hpf_hov = self.hover == HitZone::HpfToggle;
                self.paint_btn_box(
                    dc,
                    138,
                    280,
                    217,
                    306,
                    if hpf_on {
                        p.lime
                    } else if hpf_hov {
                        p.hover
                    } else {
                        p.inset
                    },
                    if hpf_on { p.lime } else { p.border },
                    hpf_on,
                );
                draw_text(
                    dc,
                    "HPF 80Hz",
                    self.s(138),
                    self.s(280),
                    self.s(217),
                    self.s(306),
                    self.fonts.mono_tiny,
                    if hpf_on { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );

                let cmp_on = self.cfg.compressor;
                let cmp_hov = self.hover == HitZone::CompToggle;
                self.paint_btn_box(
                    dc,
                    221,
                    280,
                    299,
                    306,
                    if cmp_on {
                        p.sky
                    } else if cmp_hov {
                        p.hover
                    } else {
                        p.inset
                    },
                    if cmp_on { p.sky } else { p.border },
                    cmp_on,
                );
                draw_text(
                    dc,
                    "COMPRESS",
                    self.s(221),
                    self.s(280),
                    self.s(299),
                    self.s(306),
                    self.fonts.mono_tiny,
                    if cmp_on { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );

                // Row 3 (y = 313..339): Live Stereo Phase Correlation Strip (Φ -1..0..+1)
                fill_round_rect(
                    dc,
                    self.s(138),
                    self.s(313),
                    self.s(299),
                    self.s(339),
                    self.s(p.btn_r),
                    p.inset,
                    p.border,
                );
                draw_text(
                    dc,
                    "Φ",
                    self.s(144),
                    self.s(313),
                    self.s(158),
                    self.s(339),
                    self.fonts.mono_tiny,
                    p.muted,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                let cl = self.s(159);
                let cw = self.s(92);
                let cy = self.s(323);
                let ch = self.s(5).max(4);
                fill_round_rect(
                    dc,
                    cl,
                    cy,
                    cl + cw,
                    cy + ch,
                    ch,
                    rgb(0x1E, 0x21, 0x2A),
                    rgb(0x1E, 0x21, 0x2A),
                );
                let c_mid = cl + cw / 2;
                fill_rect(dc, c_mid, cy - 1, c_mid + 1, cy + ch + 1, p.border);
                if self.telemetry.active {
                    let norm = ((self.smooth_corr + 1.0) * 0.5).clamp(0.0, 1.0);
                    let mx = cl + ((cw as f32) * norm) as i32;
                    let c_col = if self.smooth_corr < -0.35 {
                        p.rose
                    } else if self.smooth_corr > 0.96 {
                        p.gold
                    } else {
                        p.lime
                    };
                    let (fl, fr) = if mx >= c_mid { (c_mid, mx) } else { (mx, c_mid) };
                    if fr - fl >= 2 {
                        fill_round_rect(dc, fl, cy, fr, cy + ch, ch, c_col, c_col);
                    }
                    fill_rect(dc, mx - 1, cy - 1, mx + 2, cy + ch + 1, p.bright);
                }
                let ph_s = if self.telemetry.gate_closed {
                    "GATE".to_string()
                } else if self.telemetry.active {
                    format!("{:+.2}", self.smooth_corr)
                } else {
                    "0.00".to_string()
                };
                draw_text(
                    dc,
                    &ph_s,
                    self.s(254),
                    self.s(313),
                    self.s(294),
                    self.s(339),
                    self.fonts.mono_tiny,
                    if self.telemetry.active { p.bright } else { p.subtle },
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            // --- Profiles Card (y = 356..408) ---
            unsafe {
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(356),
                    self.s(308),
                    self.s(408),
                    self.s(p.card_r),
                    p.surface,
                    p.border,
                );
                draw_text(
                    dc,
                    "Profiles",
                    self.s(20),
                    self.s(360),
                    self.s(160),
                    self.s(375),
                    self.fonts.bold,
                    p.bright,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    detected.map(|pr| pr.label()).unwrap_or("Custom"),
                    self.s(180),
                    self.s(360),
                    self.s(300),
                    self.s(375),
                    self.fonts.mono_tiny,
                    if detected.is_some() { p.sky } else { p.muted },
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            let pw = 66;
            let pgap = 5;
            for (i, &prof) in AudioProfile::ALL.iter().enumerate() {
                let bx = 20 + (i as i32) * (pw + pgap);
                let active = detected == Some(prof);
                let hov = self.hover == HitZone::ProfileBtn(i);
                let act_col = if prof == AudioProfile::Boost { p.rose } else { p.sky };
                let bg = if active {
                    act_col
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active { act_col } else { p.border };
                unsafe {
                    self.paint_btn_box(dc, bx, 378, bx + pw, 401, bg, bdr, active);
                    draw_text(
                        dc,
                        prof.label(),
                        self.s(bx),
                        self.s(378),
                        self.s(bx + pw),
                        self.s(401),
                        self.fonts.bold,
                        if active { p.on_accent } else { p.text },
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            }

            // --- Quick Voice Bitrate Card (y = 416..468) ---
            unsafe { self.paint_bitrate_strip(dc, 416, 468, 439, 461) };
        } else {
            // --- Optimized Horizontal Layout (01 Mana, 02 Field OLED, 04 Analog VU Rack) ---
            // Master Stereo Card (y = 172..214)
            unsafe {
                let m_bg = if self.hover == HitZone::MasterToggle {
                    p.hover
                } else {
                    p.surface
                };
                let m_bdr = if self.cfg.enabled { p.sky } else { p.border };
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(172),
                    self.s(308),
                    self.s(214),
                    self.s(p.card_r),
                    m_bg,
                    m_bdr,
                );
                draw_text(
                    dc,
                    "Stereo Microphone",
                    self.s(22),
                    self.s(176),
                    self.s(244),
                    self.s(194),
                    self.fonts.bold,
                    p.bright,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    &sub_line,
                    self.s(22),
                    self.s(193),
                    self.s(244),
                    self.s(210),
                    self.fonts.small,
                    if self.master_dirty { p.gold } else { p.muted },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                self.paint_switch(dc, self.s(262), self.s(183), self.cfg.enabled);
            }

            // Profiles Card (y = 222..276)
            unsafe {
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(222),
                    self.s(308),
                    self.s(276),
                    self.s(p.card_r),
                    p.surface,
                    p.border,
                );
                draw_text(
                    dc,
                    "Profiles",
                    self.s(20),
                    self.s(226),
                    self.s(160),
                    self.s(242),
                    self.fonts.bold,
                    p.bright,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    detected.map(|pr| pr.label()).unwrap_or("Custom"),
                    self.s(180),
                    self.s(226),
                    self.s(300),
                    self.s(242),
                    self.fonts.mono_tiny,
                    if detected.is_some() { p.sky } else { p.muted },
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            let pw = 66;
            let pgap = 5;
            for (i, &prof) in AudioProfile::ALL.iter().enumerate() {
                let bx = 20 + (i as i32) * (pw + pgap);
                let active = detected == Some(prof);
                let hov = self.hover == HitZone::ProfileBtn(i);
                let act_col = if prof == AudioProfile::Boost { p.rose } else { p.sky };
                let bg = if active {
                    act_col
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active { act_col } else { p.border };
                unsafe {
                    self.paint_btn_box(dc, bx, 246, bx + pw, 269, bg, bdr, active);
                    draw_text(
                        dc,
                        prof.label(),
                        self.s(bx),
                        self.s(246),
                        self.s(bx + pw),
                        self.s(269),
                        self.fonts.bold,
                        if active { p.on_accent } else { p.text },
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            }

            // Volume Booster Card (y = 284..394)
            let gain_text = if self.cfg.gain_db > 0 {
                format!("+{} dB", self.cfg.gain_db)
            } else {
                format!("{} dB", self.cfg.gain_db)
            };
            let gain_col = if self.cfg.gain_db > 15 {
                p.rose
            } else if self.cfg.gain_db > 0 {
                p.lime
            } else {
                p.sky
            };
            unsafe {
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(284),
                    self.s(308),
                    self.s(394),
                    self.s(p.card_r),
                    p.surface,
                    p.border,
                );
                draw_text(
                    dc,
                    "Volume Booster",
                    self.s(20),
                    self.s(291),
                    self.s(124),
                    self.s(309),
                    self.fonts.bold,
                    p.bright,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                let hc_hov = self.hover == HitZone::HardClipToggle;
                let hc_bg = if self.cfg.hard_clip {
                    p.rose
                } else if hc_hov {
                    p.hover
                } else {
                    p.inset
                };
                let hc_bdr = if self.cfg.hard_clip { p.rose } else { p.border };
                self.paint_btn_box(dc, 126, 291, 184, 309, hc_bg, hc_bdr, self.cfg.hard_clip);
                draw_text(
                    dc,
                    if self.cfg.hard_clip { "HARD" } else { "SOFT" },
                    self.s(126),
                    self.s(291),
                    self.s(184),
                    self.s(309),
                    self.fonts.mono_tiny,
                    if self.cfg.hard_clip { p.on_accent } else { p.muted },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                if self.telemetry.clipping {
                    fill_round_rect(
                        dc,
                        self.s(190),
                        self.s(293),
                        self.s(236),
                        self.s(307),
                        self.s(4),
                        p.inset,
                        p.rose,
                    );
                    draw_text(
                        dc,
                        if self.cfg.hard_clip { "CLIP" } else { "LIMIT" },
                        self.s(190),
                        self.s(293),
                        self.s(236),
                        self.s(307),
                        self.fonts.mono_tiny,
                        p.rose,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
                draw_text(
                    dc,
                    &gain_text,
                    self.s(238),
                    self.s(291),
                    self.s(300),
                    self.s(309),
                    self.fonts.mono_bold,
                    gain_col,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            let btn_w = 52;
            let btn_gap = 5;
            for (i, (&db, &lbl)) in GAIN_PRESETS.iter().zip(GAIN_LABELS.iter()).enumerate() {
                let bx = 20 + (i as i32) * (btn_w + btn_gap);
                let active = self.cfg.gain_db == db;
                let hovered = self.hover == HitZone::GainPreset(i);
                let act_col = if db > 15 { p.rose } else { p.sky };
                let fill = if active {
                    act_col
                } else if hovered {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active { act_col } else { p.border };
                unsafe {
                    self.paint_btn_box(dc, bx, 318, bx + btn_w, 342, fill, bdr, active);
                    draw_text(
                        dc,
                        lbl,
                        self.s(bx),
                        self.s(318),
                        self.s(bx + btn_w),
                        self.s(342),
                        self.fonts.bold,
                        if active { p.on_accent } else { p.text },
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            }

            unsafe {
                self.paint_slider_bar(
                    dc,
                    24,
                    296,
                    362,
                    (self.cfg.gain_db - MIN_GAIN_DB) as f32 / (MAX_GAIN_DB - MIN_GAIN_DB) as f32,
                    (0 - MIN_GAIN_DB) as f32 / (MAX_GAIN_DB - MIN_GAIN_DB) as f32,
                    gain_col,
                );
                // Calibrated scale legend underneath gain slider
                draw_text(
                    dc,
                    "-12 dB",
                    self.s(20),
                    self.s(374),
                    self.s(72),
                    self.s(389),
                    self.fonts.mono_tiny,
                    p.subtle,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    "0 dB",
                    self.s(84),
                    self.s(374),
                    self.s(122),
                    self.s(389),
                    self.fonts.mono_tiny,
                    p.muted,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    "+30 dB · Scroll / Dbl-click",
                    self.s(146),
                    self.s(374),
                    self.s(300),
                    self.s(389),
                    self.fonts.mono_tiny,
                    p.subtle,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            // --- Quick Voice Bitrate Card (y = 402..464) ---
            unsafe { self.paint_bitrate_strip(dc, 402, 464, 428, 453) };
        }
    }

    unsafe fn paint_tab_dsp(&self, dc: HDC) {
        let p = self.pal();
        // --- Spatial Card (y = 170..268) ---
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(170),
                self.s(308),
                self.s(268),
                self.s(p.card_r),
                p.surface,
                p.border,
            );
            draw_text(
                dc,
                "Stereo Spatializer",
                self.s(20),
                self.s(175),
                self.s(200),
                self.s(192),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Swap L/R toggle pill
            let sw_hov = self.hover == HitZone::SwapLrToggle;
            let sw_bg = if self.cfg.swap_lr {
                p.sky
            } else if sw_hov {
                p.hover
            } else {
                p.inset
            };
            self.paint_btn_box(
                dc,
                234,
                175,
                300,
                193,
                sw_bg,
                if self.cfg.swap_lr { p.sky } else { p.border },
                self.cfg.swap_lr,
            );
            draw_text(
                dc,
                "Swap L/R",
                self.s(234),
                self.s(175),
                self.s(300),
                self.s(193),
                self.fonts.tiny,
                if self.cfg.swap_lr { p.on_accent } else { p.text },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Width row (y = 196..214)
            draw_text(
                dc,
                "Width",
                self.s(20),
                self.s(196),
                self.s(76),
                self.s(214),
                self.fonts.small,
                p.text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_slider_bar(
                dc,
                82,
                252,
                205,
                (self.cfg.stereo_width as f32) / 200.0,
                0.5,
                if self.cfg.stereo_width == 0 {
                    p.gold
                } else {
                    p.sky
                },
            );
            draw_text(
                dc,
                &format!("{}%", self.cfg.stereo_width),
                self.s(258),
                self.s(196),
                self.s(300),
                self.s(214),
                self.fonts.mono_tiny,
                p.bright,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Balance row (y = 216..234)
            draw_text(
                dc,
                "Balance",
                self.s(20),
                self.s(216),
                self.s(76),
                self.s(234),
                self.fonts.small,
                p.text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_slider_bar(
                dc,
                82,
                252,
                225,
                (self.cfg.balance + 100) as f32 / 200.0,
                0.5,
                p.purple,
            );
            let bal_txt = if self.cfg.balance == 0 {
                "C".to_string()
            } else if self.cfg.balance < 0 {
                format!("L{}", -self.cfg.balance)
            } else {
                format!("R{}", self.cfg.balance)
            };
            draw_text(
                dc,
                &bal_txt,
                self.s(258),
                self.s(216),
                self.s(300),
                self.s(234),
                self.fonts.mono_tiny,
                p.bright,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Haas Mono->Stereo pills (y = 240..260)
            draw_text(
                dc,
                "Haas",
                self.s(20),
                self.s(240),
                self.s(64),
                self.s(260),
                self.fonts.small,
                p.text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let hw = 44;
            let hgap = 4;
            for (i, (&ms, &lbl)) in HAAS_PRESETS.iter().zip(HAAS_LABELS.iter()).enumerate() {
                let bx = 66 + (i as i32) * (hw + hgap);
                let active = self.cfg.haas_ms == ms;
                let hov = self.hover == HitZone::HaasPreset(i);
                let bg = if active {
                    if ms == 0 { p.sky } else { p.lime }
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active { bg } else { p.border };
                self.paint_btn_box(dc, bx, 240, bx + hw, 260, bg, bdr, active);
                draw_text(
                    dc,
                    lbl,
                    self.s(bx),
                    self.s(240),
                    self.s(bx + hw),
                    self.s(260),
                    self.fonts.tiny,
                    if active { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // --- 3-Band EQ Card (y = 274..372) ---
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(274),
                self.s(308),
                self.s(372),
                self.s(p.card_r),
                p.surface,
                p.border,
            );
            draw_text(
                dc,
                "3-Band EQ",
                self.s(20),
                self.s(279),
                self.s(200),
                self.s(296),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let rst_hov = self.hover == HitZone::EqResetBtn;
            self.paint_btn_box(
                dc,
                252,
                279,
                300,
                297,
                if rst_hov { p.hover } else { p.inset },
                if rst_hov { p.sky } else { p.border },
                false,
            );
            draw_text(
                dc,
                "Reset",
                self.s(252),
                self.s(279),
                self.s(300),
                self.s(297),
                self.fonts.tiny,
                p.text,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let eq_rows = [
                ("Bass", self.cfg.eq_bass_db, 301, p.rose),
                ("Mid", self.cfg.eq_mid_db, 323, p.gold),
                ("Treble", self.cfg.eq_treble_db, 345, p.sky),
            ];
            for (lbl, db, y, col) in eq_rows {
                draw_text(
                    dc,
                    lbl,
                    self.s(20),
                    self.s(y),
                    self.s(76),
                    self.s(y + 18),
                    self.fonts.small,
                    p.text,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                let frac = (db - MIN_EQ_DB) as f32 / (MAX_EQ_DB - MIN_EQ_DB) as f32;
                self.paint_slider_bar(dc, 82, 252, y + 9, frac, 0.5, col);
                let txt = if db > 0 {
                    format!("+{db}dB")
                } else {
                    format!("{db}dB")
                };
                draw_text(
                    dc,
                    &txt,
                    self.s(258),
                    self.s(y),
                    self.s(300),
                    self.s(y + 18),
                    self.fonts.mono_tiny,
                    if db == 0 { p.muted } else { p.bright },
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // --- Dynamics Card (y = 378..468) ---
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(378),
                self.s(308),
                self.s(468),
                self.s(p.card_r),
                p.surface,
                p.border,
            );
            draw_text(
                dc,
                "Dynamics & Gate",
                self.s(20),
                self.s(382),
                self.s(220),
                self.s(398),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if self.telemetry.gate_closed {
                draw_text(
                    dc,
                    "MUTED",
                    self.s(240),
                    self.s(382),
                    self.s(300),
                    self.s(398),
                    self.fonts.mono_tiny,
                    p.sky,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            let dyn_btns = [
                (HitZone::HpfToggle, "HPF 80Hz", self.cfg.hpf_enabled, 20, 110, p.lime),
                (HitZone::CompToggle, "Compress", self.cfg.compressor, 115, 205, p.sky),
                (HitZone::HardClipToggle, "Hard Clip", self.cfg.hard_clip, 210, 300, p.rose),
            ];
            for (hz, lbl, on, l, r, col) in dyn_btns {
                let hov = self.hover == hz;
                let bg = if on {
                    col
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if on { col } else { p.border };
                self.paint_btn_box(dc, l, 404, r, 426, bg, bdr, on);
                draw_text(
                    dc,
                    lbl,
                    self.s(l),
                    self.s(404),
                    self.s(r),
                    self.s(426),
                    self.fonts.bold,
                    if on { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            draw_text(
                dc,
                "Gate",
                self.s(20),
                self.s(438),
                self.s(64),
                self.s(458),
                self.fonts.small,
                p.text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let gw = 44;
            let ggap = 4;
            for (i, (&db, &lbl)) in GATE_PRESETS.iter().zip(GATE_LABELS.iter()).enumerate() {
                let bx = 66 + (i as i32) * (gw + ggap);
                let active = self.cfg.gate_db == db;
                let hov = self.hover == HitZone::GatePreset(i);
                let bg = if active {
                    if db == GATE_OFF_DB { p.sky } else { p.purple }
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active { bg } else { p.border };
                self.paint_btn_box(dc, bx, 438, bx + gw, 458, bg, bdr, active);
                draw_text(
                    dc,
                    lbl,
                    self.s(bx),
                    self.s(438),
                    self.s(bx + gw),
                    self.s(458),
                    self.fonts.tiny,
                    if active { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }
    }

    unsafe fn paint_tab_loudmic(&self, dc: HDC) {
        let p = self.pal();
        let lm_prof = LoudMicProfile::detect(&self.cfg);
        let lm_on = self.cfg.loudmic_enabled;

        // --- Card 1: LoudMic Master + LoudMic-Only Profiles (y = 170..234) ---
        unsafe {
            let m_bg = if self.hover == HitZone::LoudMicToggle {
                p.hover
            } else {
                p.surface
            };
            let m_bdr = if lm_on { p.rose } else { p.border };
            fill_round_rect(
                dc,
                self.s(12),
                self.s(170),
                self.s(308),
                self.s(234),
                self.s(p.card_r),
                m_bg,
                m_bdr,
            );
            draw_text(
                dc,
                "LOUD Engine",
                self.s(20),
                self.s(174),
                self.s(150),
                self.s(194),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                lm_prof.map(|pr| pr.label()).unwrap_or("Custom"),
                self.s(154),
                self.s(174),
                self.s(254),
                self.s(194),
                self.fonts.mono_tiny,
                if lm_on { p.rose } else { p.muted },
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_switch(dc, self.s(262), self.s(176), lm_on);

            let pw = 66;
            let pgap = 5;
            for (i, &prof) in LoudMicProfile::ALL.iter().enumerate() {
                let bx = 20 + (i as i32) * (pw + pgap);
                let active = lm_prof == Some(prof);
                let hov = self.hover == HitZone::LoudMicProfileBtn(i);
                let act_col = match prof {
                    LoudMicProfile::Off => p.sky,
                    LoudMicProfile::Broadcast => p.lime,
                    LoudMicProfile::Punch => p.gold,
                    LoudMicProfile::Overdrive => p.rose,
                };
                let bg = if active {
                    act_col
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active || hov { act_col } else { p.border };
                self.paint_btn_box(dc, bx, 202, bx + pw, 226, bg, bdr, active);
                draw_text(
                    dc,
                    prof.label(),
                    self.s(bx),
                    self.s(202),
                    self.s(bx + pw),
                    self.s(226),
                    self.fonts.small,
                    if active { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // --- Card 2: 5 Interactive Loudness Stages (y = 240..396) ---
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(240),
                self.s(308),
                self.s(396),
                self.s(p.card_r),
                p.surface,
                p.border,
            );

            let stages: [(&str, HitZone, bool, f32, String, COLORREF); 5] = [
                (
                    "MAXIMIZE",
                    HitZone::LoudMaxToggle,
                    lm_on && self.cfg.loud_maximizer,
                    (self.cfg.loud_max_amount as f32) / 100.0,
                    format!("{}%", self.cfg.loud_max_amount),
                    p.rose,
                ),
                (
                    "3B OTT",
                    HitZone::LoudOttToggle,
                    lm_on && self.cfg.loud_ott,
                    (self.cfg.loud_ott_amount as f32) / 100.0,
                    format!("{}%", self.cfg.loud_ott_amount),
                    p.purple,
                ),
                (
                    "3k PUNCH",
                    HitZone::LoudPresToggle,
                    lm_on && self.cfg.loud_presence,
                    (self.cfg.loud_presence_db as f32) / (MAX_PRESENCE_DB as f32),
                    format!("+{}dB", self.cfg.loud_presence_db),
                    p.gold,
                ),
                (
                    "TUBE SAT",
                    HitZone::LoudSatToggle,
                    lm_on && self.cfg.loud_saturator,
                    (self.cfg.loud_sat_drive as f32) / 100.0,
                    format!("{}%", self.cfg.loud_sat_drive),
                    p.rose,
                ),
                (
                    "MID PUSH",
                    HitZone::LoudMidToggle,
                    lm_on && self.cfg.loud_mid_boost,
                    (self.cfg.loud_mid_boost_db as f32) / (MAX_MID_BOOST_DB as f32),
                    format!("+{}dB", self.cfg.loud_mid_boost_db),
                    p.sky,
                ),
            ];

            for (idx, (lbl, tog_hz, on, frac, val_txt, col)) in stages.iter().enumerate() {
                let ry = 247 + (idx as i32) * 29;
                let hov = self.hover == *tog_hz;
                let bg = if *on {
                    *col
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if *on || hov { *col } else { p.border };
                self.paint_btn_box(dc, 18, ry, 96, ry + 22, bg, bdr, *on);
                draw_text(
                    dc,
                    lbl,
                    self.s(18),
                    self.s(ry),
                    self.s(96),
                    self.s(ry + 22),
                    self.fonts.mono_tiny,
                    if *on { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );

                self.paint_slider_bar(
                    dc,
                    106,
                    252,
                    ry + 11,
                    *frac,
                    0.0,
                    if *on { *col } else { p.subtle },
                );

                draw_text(
                    dc,
                    val_txt,
                    self.s(256),
                    self.s(ry),
                    self.s(302),
                    self.s(ry + 22),
                    self.fonts.mono_tiny,
                    if *on { p.bright } else { p.muted },
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // --- Card 3: Raw Opus Output Stage + Pre-APM Bypass (y = 402..468) ---
        unsafe {
            let gbx = self.cfg.gate_boost_x;
            fill_round_rect(
                dc,
                self.s(12),
                self.s(402),
                self.s(308),
                self.s(468),
                self.s(p.card_r),
                p.surface,
                if gbx > 1 { p.rose } else { p.border },
            );
            draw_text(
                dc,
                "Raw Opus Stage",
                self.s(20),
                self.s(406),
                self.s(190),
                self.s(426),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let apm_on = lm_on && self.cfg.loud_raw_apm;
            let apm_hov = self.hover == HitZone::LoudRawApmToggle;
            let apm_bg = if apm_on {
                p.lime
            } else if apm_hov {
                p.hover
            } else {
                p.inset
            };
            let apm_bdr = if apm_on || apm_hov { p.lime } else { p.border };
            self.paint_btn_box(dc, 212, 407, 300, 425, apm_bg, apm_bdr, apm_on);
            draw_text(
                dc,
                if apm_on { "RAW APM ON" } else { "RAW APM" },
                self.s(212),
                self.s(407),
                self.s(300),
                self.s(425),
                self.fonts.mono_tiny,
                if apm_on { p.on_accent } else { p.muted },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            draw_text(
                dc,
                "Gate",
                self.s(20),
                self.s(434),
                self.s(54),
                self.s(458),
                self.fonts.mono_tiny,
                if gbx > 1 { p.rose } else { p.muted },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let gbw = 45;
            let gbgap = 4;
            for (i, (&mult, &lbl)) in GATE_BOOST_PRESETS
                .iter()
                .zip(GATE_BOOST_ALL_LABELS.iter())
                .enumerate()
            {
                let bx = 58 + (i as i32) * (gbw + gbgap);
                let active = gbx == mult;
                let hov = self.hover == HitZone::LoudGatePreset(i);
                let act_col = match mult {
                    1 => p.sky,
                    2 => p.lime,
                    5 => p.gold,
                    _ => p.rose,
                };
                let bg = if active {
                    act_col
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active || hov { act_col } else { p.border };
                self.paint_btn_box(dc, bx, 434, bx + gbw, 458, bg, bdr, active);
                draw_text(
                    dc,
                    lbl,
                    self.s(bx),
                    self.s(434),
                    self.s(bx + gbw),
                    self.s(458),
                    self.fonts.mono_tiny,
                    if active { p.on_accent } else { p.text },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }
    }

    unsafe fn paint_tab_codec(&self, dc: HDC) {
        let p = self.pal();
        // --- Voice Bitrate Card (y = 170..222) ---
        let br_right = if self.cfg.bitrate_kbps == 0 {
            format!("Auto ({}k)", self.telemetry.discord_bitrate_kbps)
        } else {
            format!("{}k (~{}k wire)", self.cfg.bitrate_kbps, self.cfg.bitrate_kbps + 25)
        };
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(170),
                self.s(308),
                self.s(222),
                self.s(p.card_r),
                p.surface,
                p.border,
            );
            draw_text(
                dc,
                "Voice Bitrate",
                self.s(20),
                self.s(174),
                self.s(146),
                self.s(190),
                self.fonts.bold,
                p.bright,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &br_right,
                self.s(148),
                self.s(174),
                self.s(300),
                self.s(190),
                self.fonts.mono_tiny,
                p.sky,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let bw = 44;
            let bgap = 4;
            for (i, (&kbps, &lbl)) in BITRATE_PRESETS.iter().zip(BITRATE_LABELS.iter()).enumerate()
            {
                let bx = 18 + (i as i32) * (bw + bgap);
                let active = self.cfg.bitrate_kbps == kbps;
                let hov = self.hover == HitZone::BitratePreset(i);
                let bg = if active {
                    p.sky
                } else if hov {
                    p.hover
                } else {
                    p.inset
                };
                let bdr = if active || hov { p.sky } else { p.border };
                let fg = if active { p.on_accent } else { p.text };
                self.paint_btn_box(dc, bx, 194, bx + bw, 216, bg, bdr, active);
                draw_text(
                    dc,
                    lbl,
                    self.s(bx),
                    self.s(194),
                    self.s(bx + bw),
                    self.s(216),
                    self.fonts.mono_tiny,
                    fg,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // --- 9 Opus, APM, Mic Test & Voice Msg Toggles Card (y = 228..394) ---
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(228),
                self.s(308),
                self.s(394),
                self.s(p.card_r),
                p.surface,
                p.border,
            );
        }
        let values = [
            self.cfg.cbr,
            self.cfg.force_celt,
            self.cfg.music_signal,
            self.cfg.fullband,
            self.cfg.disable_dtx,
            self.cfg.complexity == 10 && self.cfg.lsb_depth == 24,
            self.cfg.apm_stereo_guard,
            self.cfg.mic_test_stereo,
            self.cfg.voice_msg_stereo,
        ];
        let vm_tag = format!("{}k", self.cfg.voice_msg_bitrate_kbps);
        for (i, (&lbl, &on)) in TOGGLE_LABELS.iter().zip(values.iter()).enumerate() {
            let ry = 230 + (i as i32) * 18;
            if self.hover == HitZone::CodecToggle(i) {
                unsafe {
                    fill_round_rect(
                        dc,
                        self.s(15),
                        self.s(ry),
                        self.s(305),
                        self.s(ry + 18),
                        self.s(4),
                        p.hover,
                        p.hover,
                    );
                }
            }
            let status_txt = if i == 8 && on {
                vm_tag.as_str()
            } else if i == 0 && !on {
                "CVBR"
            } else if i == 5 && !on {
                "C8"
            } else if on {
                "ON"
            } else {
                "OFF"
            };
            unsafe {
                fill_circle(
                    dc,
                    self.s(21),
                    self.s(ry + 6),
                    self.s(5),
                    if on { p.lime } else { p.subtle },
                );
                draw_text(
                    dc,
                    lbl,
                    self.s(34),
                    self.s(ry),
                    self.s(252),
                    self.s(ry + 18),
                    self.fonts.reg,
                    if on { p.bright } else { p.muted },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    status_txt,
                    self.s(258),
                    self.s(ry),
                    self.s(300),
                    self.s(ry + 18),
                    self.fonts.mono_tiny,
                    if on { p.sky } else { p.subtle },
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // --- Setup & Updates Card (y = 400..468) ---
        let (checking, _, _, _, _, upd_msg) = crate::update_status_snapshot();
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(400),
                self.s(308),
                self.s(468),
                self.s(p.card_r),
                p.surface,
                p.border,
            );

            let snd_hov = self.hover == HitZone::OpenSoundBtn;
            self.paint_btn_box(
                dc,
                18,
                406,
                108,
                432,
                if snd_hov { p.hover } else { p.inset },
                if snd_hov { p.sky } else { p.border },
                false,
            );
            draw_text(
                dc,
                "Sound",
                self.s(18),
                self.s(406),
                self.s(108),
                self.s(432),
                self.fonts.bold,
                p.text,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let chk_mic_hov = self.hover == HitZone::WasapiRecheck;
            self.paint_btn_box(
                dc,
                114,
                406,
                204,
                432,
                if chk_mic_hov { p.hover } else { p.inset },
                if chk_mic_hov { p.sky } else { p.border },
                false,
            );
            draw_text(
                dc,
                "Recheck Mic",
                self.s(114),
                self.s(406),
                self.s(204),
                self.s(432),
                self.fonts.bold,
                p.text,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let upd_hov = self.hover == HitZone::CheckUpdateBtn;
            self.paint_btn_box(
                dc,
                210,
                406,
                302,
                432,
                if upd_hov { p.hover } else { p.inset },
                if upd_hov { p.sky } else { p.border },
                false,
            );
            draw_text(
                dc,
                if checking { "Checking..." } else { "Updates" },
                self.s(210),
                self.s(406),
                self.s(302),
                self.s(432),
                self.fonts.bold,
                p.bright,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let st_txt = if upd_msg.is_empty() {
                format!(
                    "Installed v{} · Right-click bitrate for finer steps",
                    updater::APP_VERSION
                )
            } else {
                upd_msg
            };
            draw_text(
                dc,
                &st_txt,
                self.s(18),
                self.s(440),
                self.s(302),
                self.s(462),
                self.fonts.tiny,
                p.muted,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_footer(&self, dc: HDC) {
        let p = self.pal();
        let link_hovered = self.hover == HitZone::CreditsLink;
        unsafe {
            draw_text(
                dc,
                "by 99f9 · github.com/99f9",
                self.s(12),
                self.s(474),
                self.s(308),
                self.s(490),
                if link_hovered {
                    self.fonts.bold_underline
                } else {
                    self.fonts.bold
                },
                if link_hovered { p.rose } else { p.sky },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &format!(
                    "v{} · {} · Alt+Shift+S",
                    updater::APP_VERSION,
                    self.cfg.ui_theme.short_label()
                ),
                self.s(12),
                self.s(490),
                self.s(308),
                self.s(505),
                self.fonts.small,
                p.subtle,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Dynamic remote announcement strip (y = 510..540) — only rendered in Banner mode when active & not dismissed
            if let Some(ann) = self
                .visible_announcement()
                .filter(|a| a.display == AnnouncementDisplay::Banner)
            {
                let act_hovered = self.hover == HitZone::AnnouncementAction;
                let dis_hovered = self.hover == HitZone::AnnouncementDismiss;
                let (accent, cta_ink) = match ann.level {
                    AnnouncementLevel::Promo | AnnouncementLevel::Warn => {
                        (p.gold, rgb(0x14, 0x11, 0x08))
                    }
                    AnnouncementLevel::Critical => (p.rose, COL_WHITE),
                    AnnouncementLevel::Info => (p.sky, p.on_accent),
                };
                let banner_bg =
                    mix_color(p.surface, accent, if act_hovered { 21 } else { 11 }, 100);
                let banner_bdr = if act_hovered {
                    accent
                } else {
                    mix_color(p.border, accent, 55, 100)
                };
                let banner_r = p.btn_r.clamp(4, 7);
                fill_round_rect(
                    dc,
                    self.s(12),
                    self.s(510),
                    self.s(308),
                    self.s(540),
                    self.s(banner_r),
                    banner_bg,
                    banner_bdr,
                );
                // Left vertical accent bar
                fill_round_rect(
                    dc,
                    self.s(16),
                    self.s(516),
                    self.s(19),
                    self.s(534),
                    self.s(2),
                    accent,
                    accent,
                );

                let text_right = match (ann.cta.is_some(), ann.dismissible) {
                    (true, true) => 208,
                    (true, false) => 220,
                    (false, true) => 286,
                    (false, false) => 302,
                };
                draw_text(
                    dc,
                    &ann.text,
                    self.s(24),
                    self.s(510),
                    self.s(text_right),
                    self.s(540),
                    self.fonts.tiny,
                    if act_hovered { p.bright } else { p.text },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );

                if let Some(ref cta) = ann.cta {
                    let (cta_l, cta_r) = if ann.dismissible {
                        (211, 287)
                    } else {
                        (224, 303)
                    };
                    let cta_bg = if act_hovered {
                        mix_color(accent, COL_WHITE, 22, 100)
                    } else {
                        accent
                    };
                    fill_round_rect(
                        dc,
                        self.s(cta_l),
                        self.s(515),
                        self.s(cta_r),
                        self.s(535),
                        self.s(p.btn_r.max(3)),
                        cta_bg,
                        cta_bg,
                    );
                    draw_text(
                        dc,
                        cta,
                        self.s(cta_l),
                        self.s(515),
                        self.s(cta_r),
                        self.s(535),
                        self.fonts.mono_tiny,
                        cta_ink,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                }

                if ann.dismissible {
                    if dis_hovered {
                        fill_round_rect(
                            dc,
                            self.s(290),
                            self.s(516),
                            self.s(305),
                            self.s(534),
                            self.s(3),
                            p.hover,
                            p.border,
                        );
                    }
                    draw_text(
                        dc,
                        "×",
                        self.s(290),
                        self.s(515),
                        self.s(305),
                        self.s(535),
                        self.fonts.bold,
                        if dis_hovered { p.bright } else { p.muted },
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
            }
        }
    }

    unsafe fn paint_slider_bar(
        &self,
        dc: HDC,
        l_log: i32,
        r_log: i32,
        y_log: i32,
        val_frac: f32,
        zero_frac: f32,
        col: COLORREF,
    ) {
        let p = self.pal();
        let tl = self.s(l_log);
        let tr = self.s(r_log);
        let ty = self.s(y_log);
        let th = self.s(4).max(3);
        let zx = tl + ((tr - tl) as f32 * zero_frac.clamp(0.0, 1.0)) as i32;
        let tx = tl + ((tr - tl) as f32 * val_frac.clamp(0.0, 1.0)) as i32;
        let thumb_r = self.s(6);
        unsafe {
            fill_round_rect(
                dc,
                tl,
                ty - th / 2,
                tr,
                ty + th / 2 + 1,
                th,
                p.inset,
                p.inset,
            );
            fill_rect(
                dc,
                zx,
                ty - self.s(4),
                zx + self.s(1).max(1),
                ty + self.s(5),
                p.border,
            );
            let (fl, fr) = if tx >= zx { (zx, tx) } else { (tx, zx) };
            if fr - fl >= 2 {
                fill_round_rect(dc, fl, ty - th / 2, fr, ty + th / 2 + 1, th, col, col);
            }
            if self.cfg.ui_theme.uses_analog_vu() || self.cfg.ui_theme == UiTheme::FieldOled {
                // Industrial rectangular fader cap
                let cw = self.s(5).max(4);
                let ch = self.s(7).max(6);
                fill_round_rect(
                    dc,
                    tx - cw,
                    ty - ch,
                    tx + cw,
                    ty + ch,
                    self.s(2),
                    p.bright,
                    p.inset,
                );
            } else {
                fill_circle(dc, tx - thumb_r, ty - thumb_r, thumb_r * 2, p.bright);
            }
        }
    }

    unsafe fn paint_bar(
        &self,
        dc: HDC,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        level: f32,
        peak_hold: f32,
        base_col: COLORREF,
    ) {
        let p = self.pal();
        unsafe { fill_round_rect(dc, x, y, x + w, y + h, h, p.inset, p.inset) };
        let fill_w = ((w as f32) * level.clamp(0.0, 1.0)) as i32;
        if fill_w >= 2 {
            let col = if level > 0.92 {
                p.rose
            } else if level > 0.74 {
                p.gold
            } else {
                base_col
            };
            unsafe { fill_round_rect(dc, x, y, x + fill_w.min(w), y + h, h, col, col) };
        }
        if peak_hold > 0.03 && w >= 60 {
            let px = x + (((w - 2) as f32) * peak_hold.clamp(0.0, 1.0)) as i32;
            let pcol = if peak_hold > 0.92 { p.rose } else { p.bright };
            unsafe { fill_rect(dc, px, y, px + self.s(2).max(2), y + h, pcol) };
        }
    }

    unsafe fn paint_switch(&self, dc: HDC, x: i32, y: i32, on: bool) {
        let p = self.pal();
        let sw = self.s(36);
        let sh = self.s(20);
        let track = if on { p.lime } else { p.track_off };
        let knob_d = sh - self.s(4).max(4);
        let pad = (sh - knob_d) / 2;
        let knob_x = if on { x + sw - knob_d - pad } else { x + pad };
        unsafe {
            fill_round_rect(dc, x, y, x + sw, y + sh, sh, track, track);
            fill_circle(dc, knob_x, y + pad, knob_d, COL_WHITE);
        }
    }
}

// ---------------------------------------------------------------------------
// Win32 thread & window procedure
// ---------------------------------------------------------------------------

unsafe extern "system" fn ui_thread_proc(_param: *mut c_void) -> DWORD {
    let mut gdiplus_token: usize = 0;
    let gdiplus_in = GdiplusStartupInput {
        gdiplus_version: 1,
        debug_event_callback: core::ptr::null(),
        suppress_background_thread: FALSE,
        suppress_external_codecs: FALSE,
    };
    let gdiplus_ok =
        unsafe { GdiplusStartup(&mut gdiplus_token, &gdiplus_in, core::ptr::null_mut()) } == 0;

    let hinst = UI_HMODULE.load(Ordering::Acquire) as HINSTANCE;
    let class_w = wide_z(CLASS_NAME);
    let title_w = wide_z("Phoenix Stereo");

    let wc = WNDCLASSEXW {
        cbSize: core::mem::size_of::<WNDCLASSEXW>() as UINT,
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: wnd_proc,
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: core::ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(core::ptr::null_mut(), IDC_ARROW) },
        hbrBackground: core::ptr::null_mut(),
        lpszMenuName: core::ptr::null(),
        lpszClassName: class_w.as_ptr(),
        hIconSm: core::ptr::null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class_w.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            -2000,
            -2000,
            PILL_W,
            PILL_H,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            hinst,
            core::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        if gdiplus_ok {
            unsafe { GdiplusShutdown(gdiplus_token) };
        }
        UI_RUNNING.store(false, Ordering::Release);
        return 1;
    }

    UI_HWND.store(hwnd as usize, Ordering::Release);

    unsafe {
        SetLayeredWindowAttributes(hwnd, 0, 248, LWA_ALPHA);
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const u32) as *const c_void,
            core::mem::size_of::<u32>() as DWORD,
        );
    }
    let state = Box::new(unsafe { UiState::new(hwnd) });
    let init_border = state.pal().border;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&init_border as *const COLORREF) as *const c_void,
            core::mem::size_of::<COLORREF>() as DWORD,
        );
    }
    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let mods = MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        let _ = RegisterHotKey(hwnd, HOTKEY_TOGGLE_UI, mods, b'S' as UINT);
        SetTimer(hwnd, TIMER_SYNC, 150, core::ptr::null());
        SetTimer(hwnd, TIMER_TELEMETRY, 400, core::ptr::null());
        (*state_ptr).sync_with_owner(true);
    }

    let mut msg: MSG = unsafe { core::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0) } > 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        UnregisterClassW(class_w.as_ptr(), hinst);
        if gdiplus_ok {
            GdiplusShutdown(gdiplus_token);
        }
    }
    UI_HWND.store(0, Ordering::Release);
    UI_RUNNING.store(false, Ordering::Release);
    0
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut UiState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { core::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !hdc.is_null() {
                unsafe { state.paint(hdc) };
            }
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_TIMER => {
            if wparam == TIMER_SYNC {
                unsafe { state.sync_with_owner(false) };
            } else if wparam == TIMER_TELEMETRY {
                unsafe { state.update_telemetry() };
            }
            0
        }
        WM_HOTKEY => {
            unsafe { state.handle_hotkey(wparam as i32) };
            0
        }
        WM_SETCURSOR => {
            let cursor = match state.hover {
                HitZone::HeaderDrag => IDC_SIZEALL,
                HitZone::None => IDC_ARROW,
                _ => IDC_HAND,
            };
            unsafe { SetCursor(LoadCursorW(core::ptr::null_mut(), cursor)) };
            1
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

            let px = (lparam & 0xFFFF) as i16 as i32;
            let py = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let lx = state.to_logical(px);
            let ly = state.to_logical(py);

            if state.dragging_rotary {
                let delta = ((state.rotary_start_y - ly) / 3) as i16;
                let db = (state.rotary_start_gain + delta).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                if state.cfg.gain_db != db {
                    state.cfg.gain_db = db;
                    state.slider_dirty = true;
                    crate::apply_dsp_live(&state.cfg);
                    unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                }
                return 0;
            }

            if let Some(kind) = state.dragging_slider {
                state.set_slider_from_logical_x(kind, lx, false);
                return 0;
            }

            if state.dragging_window {
                let mut pt = POINT::default();
                unsafe { GetCursorPos(&mut pt) };
                let dx = pt.x - state.drag_start_cursor.x;
                let dy = pt.y - state.drag_start_cursor.y;
                if dx.abs() > 4 || dy.abs() > 4 {
                    state.drag_moved = true;
                }
                if state.drag_moved {
                    state.cfg.ui_offset_x = state.drag_start_offset_x + state.to_logical(dx);
                    state.cfg.ui_offset_y = state.drag_start_offset_y - state.to_logical(dy);
                    unsafe { state.sync_with_owner(true) };
                }
                return 0;
            }

            let next_hover = state.hit_test(lx, ly);
            if next_hover != state.hover {
                state.hover = next_hover;
                unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
            }
            0
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse = false;
            if state.hover != HitZone::None {
                state.hover = HitZone::None;
                unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
            }
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let px = (lparam & 0xFFFF) as i16 as i32;
            let py = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let lx = state.to_logical(px);
            let ly = state.to_logical(py);
            let zone = state.hit_test(lx, ly);
            state.hover = zone;

            match zone {
                HitZone::RotaryGain => {
                    if msg == WM_LBUTTONDBLCLK {
                        state.reset_slider(SliderKind::Gain);
                    } else {
                        state.dragging_rotary = true;
                        state.rotary_start_y = ly;
                        state.rotary_start_gain = state.cfg.gain_db;
                        unsafe { SetCapture(hwnd) };
                    }
                }
                HitZone::Slider(kind) => {
                    if msg == WM_LBUTTONDBLCLK {
                        state.reset_slider(kind);
                    } else {
                        state.dragging_slider = Some(kind);
                        unsafe { SetCapture(hwnd) };
                        state.set_slider_from_logical_x(kind, lx, false);
                    }
                }
                HitZone::HeaderDrag | HitZone::PillBody => {
                    state.dragging_window = true;
                    state.drag_moved = false;
                    unsafe { GetCursorPos(&mut state.drag_start_cursor) };
                    state.drag_start_offset_x = state.cfg.ui_offset_x;
                    state.drag_start_offset_y = state.cfg.ui_offset_y;
                    unsafe { SetCapture(hwnd) };
                }
                _ => {
                    unsafe { state.handle_click(zone) };
                }
            }
            0
        }
        WM_CAPTURECHANGED => {
            let was_dragging = state.dragging_rotary
                || state.dragging_slider.is_some()
                || state.dragging_window;
            if was_dragging {
                let had_dirty = state.slider_dirty && (state.dragging_rotary || state.dragging_slider.is_some());
                state.dragging_rotary = false;
                state.dragging_slider = None;
                state.dragging_window = false;
                state.drag_moved = false;
                if had_dirty {
                    state.commit_config();
                }
                unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
            }
            0
        }
        WM_LBUTTONUP => {
            if state.dragging_rotary {
                state.dragging_rotary = false;
                unsafe { ReleaseCapture() };
                if state.slider_dirty {
                    state.commit_config();
                }
                unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                return 0;
            }
            if state.dragging_slider.is_some() {
                state.dragging_slider = None;
                unsafe { ReleaseCapture() };
                if state.slider_dirty {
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
                            let mut bl = POINT {
                                x: 0,
                                y: cr.bottom - cr.top,
                            };
                            unsafe { ClientToScreen(state.owner, &mut bl) };
                            let mut wr = RECT::default();
                            if unsafe { GetWindowRect(hwnd, &mut wr) } != FALSE {
                                state.cfg.ui_offset_x = state.to_logical(wr.left - bl.x);
                                state.cfg.ui_offset_y = state.to_logical(bl.y - wr.bottom);
                            }
                        }
                    }
                    state.commit_config();
                } else if was_pill {
                    unsafe { state.handle_click(HitZone::PillBody) };
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            if !state.is_minimized()
                && !state.is_fullscreen_announcement()
                && !((state.update_screen || state.is_critical_update())
                    && state.update_info.is_some())
            {
                let mut pt = POINT {
                    x: (lparam & 0xFFFF) as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe { ScreenToClient(hwnd, &mut pt) };
                let lx = state.to_logical(pt.x);
                let ly = state.to_logical(pt.y);
                let wheel_delta = ((wparam >> 16) & 0xFFFF) as i16;
                let dir: i16 = if wheel_delta > 0 { 1 } else { -1 };

                let gain_wheel_hit = if state.cfg.ui_theme.uses_rotary() {
                    in_rect(lx, ly, 12, 220, 308, 348)
                } else {
                    in_rect(lx, ly, 12, 284, 308, 394)
                };
                if state.tab == Tab::Main && gain_wheel_hit {
                    let step = if (wparam & MK_SHIFT) != 0 { 3 } else { 1 };
                    state.adjust_gain_by(dir * step);
                } else if state.tab == Tab::Dsp {
                    if in_rect(lx, ly, 12, 194, 308, 215) {
                        let next = (state.cfg.stereo_width as i16 + dir * 5).clamp(0, 200) as u16;
                        state.cfg.stereo_width = next;
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else if in_rect(lx, ly, 12, 215, 308, 236) {
                        state.cfg.balance = (state.cfg.balance + dir * 5).clamp(-100, 100);
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else if in_rect(lx, ly, 12, 300, 308, 322) {
                        state.cfg.eq_bass_db =
                            (state.cfg.eq_bass_db + dir as i8).clamp(MIN_EQ_DB, MAX_EQ_DB);
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else if in_rect(lx, ly, 12, 322, 308, 344) {
                        state.cfg.eq_mid_db =
                            (state.cfg.eq_mid_db + dir as i8).clamp(MIN_EQ_DB, MAX_EQ_DB);
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else if in_rect(lx, ly, 12, 344, 308, 366) {
                        state.cfg.eq_treble_db =
                            (state.cfg.eq_treble_db + dir as i8).clamp(MIN_EQ_DB, MAX_EQ_DB);
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    }
                } else if state.tab == Tab::LoudMic {
                    if in_rect(lx, ly, 12, 245, 308, 272) {
                        state.cfg.loud_max_amount =
                            (state.cfg.loud_max_amount as i16 + dir * 5).clamp(0, 100) as u8;
                        if state.cfg.loud_max_amount > 0 {
                            state.cfg.loudmic_enabled = true;
                            state.cfg.loud_maximizer = true;
                        }
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else if in_rect(lx, ly, 12, 274, 308, 301) {
                        state.cfg.loud_ott_amount =
                            (state.cfg.loud_ott_amount as i16 + dir * 5).clamp(0, 100) as u8;
                        if state.cfg.loud_ott_amount > 0 {
                            state.cfg.loudmic_enabled = true;
                            state.cfg.loud_ott = true;
                        }
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else if in_rect(lx, ly, 12, 303, 308, 330) {
                        state.cfg.loud_presence_db = (state.cfg.loud_presence_db as i16 + dir)
                            .clamp(0, MAX_PRESENCE_DB as i16)
                            as u8;
                        if state.cfg.loud_presence_db > 0 {
                            state.cfg.loudmic_enabled = true;
                            state.cfg.loud_presence = true;
                        }
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else if in_rect(lx, ly, 12, 332, 308, 359) {
                        state.cfg.loud_sat_drive =
                            (state.cfg.loud_sat_drive as i16 + dir * 5).clamp(0, 100) as u8;
                        if state.cfg.loud_sat_drive > 0 {
                            state.cfg.loudmic_enabled = true;
                            state.cfg.loud_saturator = true;
                        }
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else if in_rect(lx, ly, 12, 361, 308, 388) {
                        state.cfg.loud_mid_boost_db = (state.cfg.loud_mid_boost_db as i16 + dir)
                            .clamp(0, MAX_MID_BOOST_DB as i16)
                            as u8;
                        if state.cfg.loud_mid_boost_db > 0 {
                            state.cfg.loudmic_enabled = true;
                            state.cfg.loud_mid_boost = true;
                        }
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    }
                }
            }
            0
        }
        WM_RBUTTONUP => {
            if state.is_minimized() {
                unsafe { state.handle_click(HitZone::BtnHide) };
            } else {
                let px = (lparam & 0xFFFF) as i16 as i32;
                let py = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let lx = state.to_logical(px);
                let ly = state.to_logical(py);
                let hit = state.hit_test(lx, ly);
                if hit == HitZone::HeaderThemeCycle {
                    let prev = state.cfg.ui_theme.prev();
                    unsafe { state.apply_theme(prev) };
                } else if matches!(hit, HitZone::BitratePreset(_)) {
                    state.cfg.bitrate_kbps = match state.cfg.bitrate_kbps {
                        0 => 64,
                        1..=79 => 96,
                        80..=111 => 128,
                        112..=159 => 192,
                        160..=223 => 256,
                        224..=287 => 320,
                        288..=351 => 384,
                        352..=447 => 510,
                        _ => 0,
                    };
                    state.commit_config();
                    if state.cfg.bitrate_kbps == 0 {
                        state.show_toast("Voice Bitrate: Auto (Discord slider)");
                    } else {
                        state.show_toast(format!(
                            "Voice Bitrate: {} kbps (~{}k wire)",
                            state.cfg.bitrate_kbps,
                            state.cfg.bitrate_kbps + 25
                        ));
                    }
                    unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                } else if hit == HitZone::CodecToggle(8) {
                    state.cfg.voice_msg_bitrate_kbps = match state.cfg.voice_msg_bitrate_kbps {
                        ..=95 => 128,
                        96..=191 => 256,
                        192..=383 => 510,
                        _ => 64,
                    };
                    state.cfg.voice_msg_stereo = true;
                    state.commit_config();
                    state.show_toast(format!(
                        "Voice Msg Stereo: {} kbps",
                        state.cfg.voice_msg_bitrate_kbps
                    ));
                    unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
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
                KillTimer(hwnd, TIMER_TELEMETRY);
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
// Owner discovery & GDI drawing helpers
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
    if pid != ctx.pid {
        return TRUE;
    }
    if unsafe { IsWindowVisible(hwnd) } == FALSE {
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
    if w >= 360 && h >= 240 {
        let area = w * h;
        if area > ctx.best_area {
            ctx.best_area = area;
            ctx.best_hwnd = hwnd;
        }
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
    unsafe {
        EnumWindows(
            enum_phoenix_wnd_proc,
            (&mut ctx as *mut EnumCtx) as LPARAM,
        );
    }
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
    unsafe { get_system_dpi() }
}

unsafe fn get_system_dpi() -> i32 {
    let dc = unsafe { GetDC(core::ptr::null_mut()) };
    if dc.is_null() {
        return 96;
    }
    let dpi = unsafe { GetDeviceCaps(dc, LOGPIXELSX) };
    unsafe { ReleaseDC(core::ptr::null_mut(), dc) };
    if (72..=384).contains(&dpi) {
        dpi
    } else {
        96
    }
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
    let rc = RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    };
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        let old_brush = SelectObject(dc, brush);
        SetDCBrushColor(dc, color);
        FillRect(dc, &rc, brush);
        SelectObject(dc, old_brush);
    }
}

unsafe fn stroke_rect(dc: HDC, l: i32, t: i32, r: i32, b: i32, color: COLORREF) {
    unsafe {
        let old_pen = SelectObject(dc, GetStockObject(DC_PEN));
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        SetDCPenColor(dc, color);
        Rectangle(dc, l, t, r + 1, b + 1);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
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
        unsafe {
            fill_rect(dc, l, t, r, b, fill);
            if border != fill {
                stroke_rect(dc, l, t, r - 1, b - 1, border);
            }
        }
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
                if GdipCreatePen1(colorref_to_argb(border, 255), 1.0, GP_UNIT_PIXEL, &mut pen) == 0
                    && !pen.is_null()
                {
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

unsafe fn fill_circle_alpha(
    dc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: COLORREF,
    alpha: u8,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    unsafe {
        with_gp_graphics(dc, |g| {
            let mut brush: GpBrush = core::ptr::null_mut();
            if GdipCreateSolidFill(colorref_to_argb(color, alpha), &mut brush) == 0 && !brush.is_null()
            {
                let _ = GdipFillEllipse(g, brush, x as f32, y as f32, w as f32, h as f32);
                let _ = GdipDeleteBrush(brush);
            }
        });
    }
}

unsafe fn fill_circle_stroke(
    dc: HDC,
    x: i32,
    y: i32,
    d: i32,
    fill: COLORREF,
    border: COLORREF,
) {
    if d <= 0 {
        return;
    }
    unsafe {
        with_gp_graphics(dc, |g| {
            let mut brush: GpBrush = core::ptr::null_mut();
            if GdipCreateSolidFill(colorref_to_argb(fill, 255), &mut brush) == 0 && !brush.is_null() {
                let _ = GdipFillEllipse(g, brush, x as f32, y as f32, d as f32, d as f32);
                let _ = GdipDeleteBrush(brush);
            }
            if border != fill {
                let mut pen: GpPen = core::ptr::null_mut();
                if GdipCreatePen1(colorref_to_argb(border, 255), 1.25, GP_UNIT_PIXEL, &mut pen) == 0
                    && !pen.is_null()
                {
                    let _ = GdipDrawEllipse(g, pen, x as f32, y as f32, d as f32, d as f32);
                    let _ = GdipDeletePen(pen);
                }
            }
        });
    }
}

unsafe fn draw_line_alpha_f(
    dc: HDC,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    width: f32,
    color: COLORREF,
    alpha: u8,
) {
    unsafe {
        with_gp_graphics(dc, |g| {
            let mut pen: GpPen = core::ptr::null_mut();
            if GdipCreatePen1(
                colorref_to_argb(color, alpha),
                width.max(1.0),
                GP_UNIT_PIXEL,
                &mut pen,
            ) == 0
                && !pen.is_null()
            {
                let _ = GdipSetPenStartCap(pen, GP_LINE_CAP_ROUND);
                let _ = GdipSetPenEndCap(pen, GP_LINE_CAP_ROUND);
                let _ = GdipDrawLine(g, pen, x1 as f32, y1 as f32, x2 as f32, y2 as f32);
                let _ = GdipDeletePen(pen);
            }
        });
    }
}

unsafe fn draw_line(
    dc: HDC,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    width: i32,
    color: COLORREF,
) {
    unsafe { draw_line_alpha_f(dc, x1, y1, x2, y2, (width.max(1)) as f32, color, 255) };
}

unsafe fn draw_arc_alpha(
    dc: HDC,
    cx: i32,
    cy: i32,
    r: i32,
    start_deg: f32,
    end_deg: f32,
    width: i32,
    color: COLORREF,
    alpha: u8,
) {
    if r <= 0 {
        return;
    }
    let sweep = end_deg - start_deg;
    if sweep.abs() < 0.1 {
        return;
    }
    unsafe {
        with_gp_graphics(dc, |g| {
            let mut pen: GpPen = core::ptr::null_mut();
            if GdipCreatePen1(
                colorref_to_argb(color, alpha),
                (width.max(1)) as f32,
                GP_UNIT_PIXEL,
                &mut pen,
            ) == 0
                && !pen.is_null()
            {
                let _ = GdipSetPenStartCap(pen, GP_LINE_CAP_ROUND);
                let _ = GdipSetPenEndCap(pen, GP_LINE_CAP_ROUND);
                let d = (r * 2) as f32;
                let _ = GdipDrawArc(
                    g,
                    pen,
                    (cx - r) as f32,
                    (cy - r) as f32,
                    d,
                    d,
                    start_deg - 90.0,
                    sweep,
                );
                let _ = GdipDeletePen(pen);
            }
        });
    }
}

unsafe fn draw_arc_polyline(
    dc: HDC,
    cx: i32,
    cy: i32,
    r: i32,
    start_deg: f32,
    end_deg: f32,
    width: i32,
    color: COLORREF,
) {
    unsafe { draw_arc_alpha(dc, cx, cy, r, start_deg, end_deg, width, color, 255) };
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
    let mut rc = RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    };
    unsafe {
        DrawTextW(dc, wtext.as_ptr(), wtext.len() as i32, &mut rc, flags);
        SelectObject(dc, old_font);
    }
}
