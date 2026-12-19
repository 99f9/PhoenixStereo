//! Native Tokyo-Night docked overlay UI for `phoenix_stereo_hook.dll`.
//!
//! Runs on a dedicated Win32 GUI thread inside `Discord.exe` as a non-activating popup
//! owned by Discord Phoenix's main window (`GWLP_HWNDPARENT`):
//!   - Live L/R peak meters, L/R phase correlation meter, real-time encoded kbps readout
//!   - One-click Windows WASAPI capture format check (warns if Mono / non-48 kHz; opens mmsys.cpl)
//!   - 3 clean tabs (`Main` | `DSP` | `Codec`):
//!       * Main : Master switch, 4 named profiles (Clean/Vocal/Music/Boost), dB booster, hotkeys
//!       * DSP  : Stereo Width, Swap L/R, Balance, Haas widener, 3-Band EQ, HPF, Gate, Compressor, Hard Clip
//!       * Codec: 7 Opus/APM toggles + Sound Settings & Check Updates tools
//!   - Global hotkeys: `Alt+Shift+S` (hide/show), `Alt+Shift+T` (stereo), `Alt+Shift+B` (boost), `Alt+Shift+P` (profile)
//!   - In-app 1-click Auto-Updater screen (`Download & Install`)

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use phoenix_stereo_shared::{
    updater::{self, UpdateImportance, UpdateInfo},
    AudioProfile, StereoConfig, GATE_OFF_DB, MAX_EQ_DB, MAX_GAIN_DB, MIN_EQ_DB, MIN_GAIN_DB,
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
const HOTKEY_TOGGLE_STEREO: i32 = 0x5355; // Alt+Shift+T
const HOTKEY_TOGGLE_BOOST: i32 = 0x5356; // Alt+Shift+B
const HOTKEY_CYCLE_PROFILE: i32 = 0x5357; // Alt+Shift+P

const PILL_W: i32 = 186;
const PILL_H: i32 = 32;
const PANEL_W: i32 = 320;
const PANEL_H: i32 = 516;

const GAIN_PRESETS: [i16; 5] = [0, 6, 12, 18, 24];
const GAIN_LABELS: [&str; 5] = ["0 dB", "+6 dB", "+12 dB", "+18 dB", "+24 dB"];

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

const COL_BG: COLORREF = rgb(0x16, 0x17, 0x22);
const COL_SURFACE: COLORREF = rgb(0x1F, 0x22, 0x33);
const COL_INSET: COLORREF = rgb(0x12, 0x13, 0x1C);
const COL_HOVER: COLORREF = rgb(0x29, 0x2E, 0x44);
const COL_BORDER: COLORREF = rgb(0x2F, 0x35, 0x4F);
const COL_TEXT: COLORREF = rgb(0xC0, 0xCA, 0xF5);
const COL_BRIGHT: COLORREF = rgb(0xEB, 0xF0, 0xFF);
const COL_MUTED: COLORREF = rgb(0x78, 0x7C, 0x99);
const COL_SUBTLE: COLORREF = rgb(0x56, 0x5F, 0x89);
const COL_SKY: COLORREF = rgb(0x7A, 0xA2, 0xF7);
const COL_PURPLE: COLORREF = rgb(0xBB, 0x9A, 0xF7);
const COL_ROSE: COLORREF = rgb(0xF7, 0x76, 0x8E);
const COL_LIME: COLORREF = rgb(0x9E, 0xCE, 0x6A);
const COL_GOLD: COLORREF = rgb(0xE0, 0xAF, 0x68);
const COL_TRACK_OFF: COLORREF = rgb(0x36, 0x3D, 0x59);
const COL_WHITE: COLORREF = rgb(0xFF, 0xFF, 0xFF);

// ---------------------------------------------------------------------------
// Tabs, Sliders & Hit-testing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Main = 0,
    Dsp = 1,
    Codec = 2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Gain,
    Width,
    Balance,
    EqBass,
    EqMid,
    EqTreble,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitZone {
    None,
    PillBody,
    HeaderDrag,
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
    HardClipToggle,
    // DSP tab
    SwapLrToggle,
    HaasPreset(usize),
    EqResetBtn,
    HpfToggle,
    CompToggle,
    GatePreset(usize),
    // Sliders
    Slider(SliderKind),
    // Codec tab
    BitratePreset(usize),
    CodecToggle(usize),
    OpenSoundBtn,
    CheckUpdateBtn,
    // Footer & Update screen
    CreditsLink,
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
        if self.is_critical_update() {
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
    fn desired_size(&self) -> (i32, i32) {
        if self.is_minimized() {
            (self.s(PILL_W), self.s(PILL_H))
        } else {
            (self.s(PANEL_W), self.s(PANEL_H))
        }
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

        if !self.is_critical_update() && in_rect(lx, ly, 258, 9, 282, 33) {
            return HitZone::BtnMinimize;
        }
        if in_rect(lx, ly, 286, 9, 310, 33) {
            return HitZone::BtnHide;
        }
        if !self.update_screen && self.update_info.is_some() && in_rect(lx, ly, 156, 11, 248, 30) {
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
            if in_rect(lx, ly, 64, 476, 256, 494) {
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

        // 3-Tab bar (y = 138..164)
        if in_rect(lx, ly, 12, 138, 108, 164) {
            return HitZone::TabBtn(Tab::Main);
        }
        if in_rect(lx, ly, 112, 138, 208, 164) {
            return HitZone::TabBtn(Tab::Dsp);
        }
        if in_rect(lx, ly, 212, 138, 308, 164) {
            return HitZone::TabBtn(Tab::Codec);
        }

        match self.tab {
            Tab::Main => {
                // Master Stereo card (y = 170..208)
                if in_rect(lx, ly, 12, 170, 308, 208) {
                    return HitZone::MasterToggle;
                }
                // 4 Profile pills (y = 236..258)
                let pw = 66;
                let pgap = 5;
                for i in 0..AudioProfile::ALL.len() {
                    let bx = 20 + (i as i32) * (pw + pgap);
                    if in_rect(lx, ly, bx, 236, bx + pw, 258) {
                        return HitZone::ProfileBtn(i);
                    }
                }
                // Volume Booster card (y = 270..364)
                if in_rect(lx, ly, 126, 276, 184, 294) {
                    return HitZone::HardClipToggle;
                }
                let btn_w = 52;
                let btn_gap = 5;
                for i in 0..GAIN_PRESETS.len() {
                    let bx = 20 + (i as i32) * (btn_w + btn_gap);
                    if in_rect(lx, ly, bx, 302, bx + btn_w, 324) {
                        return HitZone::GainPreset(i);
                    }
                }
                if in_rect(lx, ly, 16, 330, 304, 358) {
                    return HitZone::Slider(SliderKind::Gain);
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
        }

        if in_rect(lx, ly, 64, 476, 256, 494) {
            return HitZone::CreditsLink;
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
                    if fast { 50 } else { 400 },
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
            target_l
        } else {
            self.meter_l * 0.78
        };
        let next_r = if target_r > self.meter_r {
            target_r
        } else {
            self.meter_r * 0.78
        };
        let next_hl = if next_l >= self.peak_hold_l {
            next_l
        } else {
            (self.peak_hold_l - 0.012).max(0.0)
        };
        let next_hr = if next_r >= self.peak_hold_r {
            next_r
        } else {
            (self.peak_hold_r - 0.012).max(0.0)
        };
        let next_corr = if snap.active {
            self.smooth_corr * 0.7 + snap.correlation * 0.3
        } else {
            self.smooth_corr * 0.8
        };

        let (u_chk, u_dl, u_stg, u_inst, u_fail, upd_msg) = crate::update_status_snapshot();
        let upd_flags = (u_chk, u_dl, u_stg, u_inst, u_fail);
        let upd_changed = upd_msg != self.last_upd_msg || upd_flags != self.last_upd_flags;

        let toast_expired = !self.toast_text.is_empty()
            && unsafe { GetTickCount64() } >= self.toast_until_tick;
        if toast_expired {
            self.toast_text.clear();
        }

        let meter_changed = (next_l - self.meter_l).abs() > 0.008
            || (next_r - self.meter_r).abs() > 0.008
            || (next_hl - self.peak_hold_l).abs() > 0.008
            || (next_hr - self.peak_hold_r).abs() > 0.008
            || (next_corr - self.smooth_corr).abs() > 0.015;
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
            || self.peak_hold_l > 0.0
            || self.peak_hold_r > 0.0;
        unsafe { self.set_telemetry_rate(need_fast) };

        if meter_changed || state_changed {
            unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
        }
    }

    unsafe fn handle_hotkey(&mut self, id: i32) {
        match id {
            HOTKEY_TOGGLE_UI => {
                self.user_hidden = !self.user_hidden;
                unsafe { self.sync_with_owner(true) };
            }
            HOTKEY_TOGGLE_STEREO => {
                if self.is_critical_update() {
                    return;
                }
                self.cfg.enabled = !self.cfg.enabled;
                self.master_dirty = true;
                self.commit_config();
                self.show_toast(if self.cfg.enabled {
                    "Hotkey: Stereo ON"
                } else {
                    "Hotkey: Stereo OFF"
                });
            }
            HOTKEY_TOGGLE_BOOST => {
                if self.is_critical_update() {
                    return;
                }
                if self.cfg.gain_db > 0 {
                    self.cfg.boost_hotkey_db = self.cfg.gain_db;
                    self.cfg.gain_db = 0;
                    self.commit_config();
                    self.show_toast("Hotkey: Boost OFF (0 dB)");
                } else {
                    let target = self.cfg.boost_hotkey_db.clamp(3, MAX_GAIN_DB);
                    self.cfg.gain_db = target;
                    self.commit_config();
                    self.show_toast(format!("Hotkey: Boost ON (+{target} dB)"));
                }
            }
            HOTKEY_CYCLE_PROFILE => {
                if self.is_critical_update() {
                    return;
                }
                let next = AudioProfile::detect(&self.cfg)
                    .map(|p| p.next())
                    .unwrap_or(AudioProfile::Vocal);
                next.apply_to(&mut self.cfg);
                self.commit_config();
                self.show_toast(format!("Hotkey: Profile -> {}", next.label()));
            }
            _ => {}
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
            HitZone::BtnMinimize => {
                if self.is_critical_update() {
                    return;
                }
                self.cfg.ui_minimized = true;
                self.update_auto_expanded = false;
                self.hover = HitZone::None;
                self.commit_config();
                unsafe { self.sync_with_owner(true) };
            }
            HitZone::BtnHide => {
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
            HitZone::HardClipToggle => {
                self.cfg.hard_clip = !self.cfg.hard_clip;
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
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

        if self.is_minimized() {
            unsafe { self.paint_pill(mem_dc, w, h) };
        } else if (self.update_screen || self.is_critical_update()) && self.update_info.is_some() {
            unsafe { self.paint_update_screen(mem_dc, w, h) };
        } else {
            unsafe { self.paint_panel(mem_dc, w, h) };
        }

        unsafe {
            BitBlt(hdc_screen, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
        }
    }

    fn status_info(&self) -> (COLORREF, &'static str) {
        if self.telemetry.hook_conflict {
            (COL_ROSE, "CONFLICT")
        } else if self.telemetry.waiting_media {
            (COL_PURPLE, "WAITING")
        } else if self.telemetry.hooks_active > 0
            && self.telemetry.hooks_active < self.telemetry.hooks_total
        {
            (COL_GOLD, "PARTIAL")
        } else if !self.cfg.enabled {
            (COL_MUTED, "DISABLED")
        } else if !self.telemetry.active {
            (COL_SKY, "STANDBY")
        } else if self.telemetry.true_stereo {
            (COL_LIME, "TRUE STEREO")
        } else {
            (COL_GOLD, "DUAL-MONO")
        }
    }

    unsafe fn paint_pill(&self, dc: HDC, w: i32, h: i32) {
        let hovered = self.hover == HitZone::PillBody;
        let has_update = self.update_info.is_some() && !self.update_dismissed;
        let (base_dot, _) = self.status_info();
        let dot_col = if has_update { COL_ROSE } else { base_dot };

        unsafe {
            fill_rect(dc, 0, 0, w, h, if hovered { COL_HOVER } else { COL_SURFACE });
            fill_rect(dc, 0, 0, w / 3, self.s(2).max(2), COL_SKY);
            fill_rect(dc, w / 3, 0, (w * 2) / 3, self.s(2).max(2), COL_PURPLE);
            fill_rect(dc, (w * 2) / 3, 0, w, self.s(2).max(2), COL_ROSE);
            let border = if hovered {
                COL_SKY
            } else if has_update {
                COL_ROSE
            } else {
                COL_BORDER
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
                    COL_ROSE
                } else if self.cfg.enabled {
                    COL_BRIGHT
                } else {
                    COL_MUTED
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
            self.paint_bar(dc, mx, y_l, mw, mh, self.meter_l, 0.0, COL_SKY);
            self.paint_bar(dc, mx, y_r, mw, mh, self.meter_r, 0.0, COL_PURPLE);
            draw_text(
                dc,
                "▴",
                self.s(164),
                0,
                w - self.s(4),
                h,
                self.fonts.bold,
                if hovered { COL_BRIGHT } else { COL_MUTED },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_update_screen(&self, dc: HDC, w: i32, h: i32) {
        let Some(ref info) = self.update_info else {
            return;
        };
        let is_critical = info.importance == UpdateImportance::Critical;
        let accent = if is_critical { COL_ROSE } else { COL_SKY };
        let (_, downloading, staged, installed, failed, status_msg) = crate::update_status_snapshot();

        unsafe {
            fill_rect(dc, 0, 0, w, h, COL_BG);
            fill_rect(dc, 0, 0, w, self.s(40), COL_SURFACE);
            if is_critical {
                fill_rect(dc, 0, 0, w, self.s(2).max(2), COL_ROSE);
            } else {
                fill_rect(dc, 0, 0, w / 3, self.s(2).max(2), COL_SKY);
                fill_rect(dc, w / 3, 0, (w * 2) / 3, self.s(2).max(2), COL_PURPLE);
                fill_rect(dc, (w * 2) / 3, 0, w, self.s(2).max(2), COL_ROSE);
            }
            fill_rect(dc, 0, self.s(39), w, self.s(40), COL_BORDER);
            stroke_rect(
                dc,
                0,
                0,
                w - 1,
                h - 1,
                if is_critical { COL_ROSE } else { COL_BORDER },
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
                COL_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let badge_txt = if is_critical { "CRITICAL" } else { "RECOMMENDED" };
            fill_round_rect(
                dc,
                self.s(154),
                self.s(11),
                self.s(252),
                self.s(30),
                self.s(6),
                COL_INSET,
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
                    COL_HOVER
                } else {
                    COL_SURFACE
                };
                fill_round_rect(
                    dc,
                    self.s(258),
                    self.s(9),
                    self.s(282),
                    self.s(33),
                    self.s(6),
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
                    COL_BRIGHT,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            let hide_bg = if self.hover == HitZone::BtnHide {
                COL_ROSE
            } else {
                COL_SURFACE
            };
            fill_round_rect(
                dc,
                self.s(286),
                self.s(9),
                self.s(310),
                self.s(33),
                self.s(6),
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
                COL_BRIGHT,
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
                COL_SURFACE,
                if is_critical { COL_ROSE } else { COL_PURPLE },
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
                if is_critical { COL_ROSE } else { COL_BRIGHT },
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
                COL_MUTED,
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
                self.s(10),
                COL_SURFACE,
                COL_BORDER,
            );
            fill_round_rect(
                dc,
                self.s(34),
                self.s(154),
                self.s(140),
                self.s(214),
                self.s(8),
                COL_INSET,
                COL_BORDER,
            );
            draw_text(
                dc,
                "INSTALLED",
                self.s(34),
                self.s(159),
                self.s(140),
                self.s(175),
                self.fonts.mono_tiny,
                COL_MUTED,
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
                COL_TEXT,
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

            let latest_col = if is_critical { COL_ROSE } else { COL_LIME };
            fill_round_rect(
                dc,
                self.s(180),
                self.s(154),
                self.s(286),
                self.s(214),
                self.s(8),
                COL_INSET,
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
                    self.s(8),
                    COL_INSET,
                    if is_critical { COL_ROSE } else { COL_PURPLE },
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
                    COL_BRIGHT,
                    DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            } else {
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(240),
                    self.s(298),
                    self.s(276),
                    self.s(8),
                    COL_INSET,
                    if is_critical { COL_ROSE } else { COL_BORDER },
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
                    if is_critical { COL_BRIGHT } else { COL_MUTED },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // Primary CTA: 1-Click Download & Install (y = 294..336)
        let inst_hov = self.hover == HitZone::UpdateInstallBtn;
        let inst_bg = if downloading {
            COL_GOLD
        } else if installed {
            COL_LIME
        } else if staged {
            if inst_hov { COL_SKY } else { COL_LIME }
        } else if is_critical || failed {
            if inst_hov { COL_PURPLE } else { COL_ROSE }
        } else if inst_hov {
            COL_PURPLE
        } else {
            COL_SKY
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
                self.s(8),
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
                COL_BG,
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
                    self.s(8),
                    if open_hov { COL_HOVER } else { COL_SURFACE },
                    if open_hov { COL_SKY } else { COL_BORDER },
                );
                draw_text(
                    dc,
                    "Open Release on GitHub  ↗",
                    self.s(22),
                    self.s(344),
                    self.s(298),
                    self.s(378),
                    self.fonts.bold,
                    COL_BRIGHT,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            } else {
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(344),
                    self.s(156),
                    self.s(378),
                    self.s(8),
                    if open_hov { COL_HOVER } else { COL_SURFACE },
                    if open_hov { COL_SKY } else { COL_BORDER },
                );
                draw_text(
                    dc,
                    "Release Page ↗",
                    self.s(22),
                    self.s(344),
                    self.s(156),
                    self.s(378),
                    self.fonts.bold,
                    COL_TEXT,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );

                let dis_hov = self.hover == HitZone::UpdateDismissBtn;
                fill_round_rect(
                    dc,
                    self.s(164),
                    self.s(344),
                    self.s(298),
                    self.s(378),
                    self.s(8),
                    if dis_hov { COL_HOVER } else { COL_SURFACE },
                    if dis_hov { COL_SKY } else { COL_BORDER },
                );
                draw_text(
                    dc,
                    "Later",
                    self.s(164),
                    self.s(344),
                    self.s(298),
                    self.s(378),
                    self.fonts.bold,
                    COL_BRIGHT,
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
                    COL_LIME
                } else if failed {
                    COL_ROSE
                } else if downloading {
                    COL_SKY
                } else if is_critical {
                    COL_GOLD
                } else {
                    COL_MUTED
                },
                DT_CENTER | DT_WORDBREAK | DT_NOPREFIX,
            );
        }

        unsafe { self.paint_footer(dc) };
    }

    unsafe fn paint_panel(&self, dc: HDC, w: i32, h: i32) {
        unsafe {
            fill_rect(dc, 0, 0, w, h, COL_BG);
            fill_rect(dc, 0, 0, w, self.s(40), COL_SURFACE);
            fill_rect(dc, 0, 0, w / 3, self.s(2).max(2), COL_SKY);
            fill_rect(dc, w / 3, 0, (w * 2) / 3, self.s(2).max(2), COL_PURPLE);
            fill_rect(dc, (w * 2) / 3, 0, w, self.s(2).max(2), COL_ROSE);
            fill_rect(dc, 0, self.s(39), w, self.s(40), COL_BORDER);
            stroke_rect(dc, 0, 0, w - 1, h - 1, COL_BORDER);
        }

        let (dot_col, badge_txt) = self.status_info();

        // Header (y = 0..40)
        unsafe {
            fill_circle(dc, self.s(14), self.s(17), self.s(7), dot_col);
            draw_text(
                dc,
                "Phoenix Stereo",
                self.s(28),
                self.s(2),
                self.s(154),
                self.s(40),
                self.fonts.title,
                COL_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let (pill_col, pill_bg, pill_txt) = if let Some(ref info) = self.update_info {
                let hov_pill = self.hover == HitZone::UpdateHeaderPill;
                (
                    if hov_pill { COL_BG } else { COL_ROSE },
                    if hov_pill { COL_ROSE } else { COL_INSET },
                    format!("↑ {}", info.latest_version),
                )
            } else {
                (dot_col, COL_INSET, badge_txt.to_string())
            };
            let pill_border = if self.update_info.is_some() {
                COL_ROSE
            } else {
                dot_col
            };
            fill_round_rect(
                dc,
                self.s(156),
                self.s(11),
                self.s(248),
                self.s(30),
                self.s(6),
                pill_bg,
                pill_border,
            );
            draw_text(
                dc,
                &pill_txt,
                self.s(156),
                self.s(11),
                self.s(248),
                self.s(30),
                self.fonts.tiny,
                pill_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let min_bg = if self.hover == HitZone::BtnMinimize {
                COL_HOVER
            } else {
                COL_SURFACE
            };
            let hide_bg = if self.hover == HitZone::BtnHide {
                COL_ROSE
            } else {
                COL_SURFACE
            };
            fill_round_rect(
                dc,
                self.s(258),
                self.s(9),
                self.s(282),
                self.s(33),
                self.s(6),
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
                COL_BRIGHT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            fill_round_rect(
                dc,
                self.s(286),
                self.s(9),
                self.s(310),
                self.s(33),
                self.s(6),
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
                COL_BRIGHT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // --- Live Signal Card (y = 46..132) ---
        let (codec_line, codec_col) = if let Some(toast) = self.active_toast() {
            (toast.to_string(), COL_SKY)
        } else if self.telemetry.hook_conflict {
            (
                "Leetcord already hooked audio (close one)".to_string(),
                COL_ROSE,
            )
        } else if self.telemetry.waiting_media {
            (
                "Waiting for Discord voice engine to load...".to_string(),
                COL_MUTED,
            )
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
                COL_BRIGHT,
            )
        } else if self.telemetry.hooks_active > 0 {
            (
                format!(
                    "{}/{} hooks armed · Join a voice channel",
                    self.telemetry.hooks_active, self.telemetry.hooks_total
                ),
                COL_MUTED,
            )
        } else {
            (
                "Join a voice channel for live stereo meters".to_string(),
                COL_MUTED,
            )
        };

        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(46),
                self.s(308),
                self.s(132),
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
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
            // L & R peak meters
            draw_text(
                dc,
                "L",
                self.s(20),
                self.s(66),
                self.s(32),
                self.s(79),
                self.fonts.mono_tiny,
                COL_SKY,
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
                COL_SKY,
            );
            draw_text(
                dc,
                "R",
                self.s(20),
                self.s(79),
                self.s(32),
                self.s(92),
                self.fonts.mono_tiny,
                COL_PURPLE,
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
                COL_PURPLE,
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
                COL_MUTED,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let cl = self.s(34);
            let cw = self.s(210);
            let cy = self.s(97);
            let ch = self.s(5).max(4);
            fill_round_rect(dc, cl, cy, cl + cw, cy + ch, ch, COL_INSET, COL_INSET);
            // Center tick (0 = ideal wide stereo)
            let cx = cl + cw / 2;
            fill_rect(dc, cx, cy - 1, cx + self.s(1).max(1), cy + ch + 1, COL_BORDER);
            if self.telemetry.active {
                let norm = ((self.smooth_corr + 1.0) * 0.5).clamp(0.0, 1.0);
                let mx = cl + ((cw as f32) * norm) as i32;
                let corr_col = if self.smooth_corr < -0.35 {
                    COL_ROSE
                } else if self.smooth_corr > 0.96 {
                    COL_GOLD
                } else {
                    COL_LIME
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
                    COL_BRIGHT,
                );
            }
            let corr_txt = if self.telemetry.gate_closed {
                "GATE".to_string()
            } else if self.telemetry.clipping {
                if self.cfg.hard_clip {
                    "CLIP".to_string()
                } else {
                    "LIMIT".to_string()
                }
            } else if self.telemetry.active {
                format!("{:+.2}", self.smooth_corr)
            } else {
                "0.00".to_string()
            };
            let corr_txt_col = if self.telemetry.gate_closed {
                COL_PURPLE
            } else if self.telemetry.clipping {
                COL_ROSE
            } else if self.telemetry.active && self.smooth_corr > 0.96 {
                COL_GOLD
            } else {
                COL_MUTED
            };
            draw_text(
                dc,
                &corr_txt,
                self.s(248),
                self.s(92),
                self.s(300),
                self.s(107),
                self.fonts.mono_tiny,
                corr_txt_col,
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // WASAPI Windows Mic Check Strip (y = 110..129)
            let w_info = self.telemetry.wasapi;
            let warn = w_info.needs_warning();
            let strip_hov = self.hover == HitZone::WasapiStrip;
            let strip_bg = if warn {
                if strip_hov { COL_HOVER } else { COL_INSET }
            } else if strip_hov {
                COL_HOVER
            } else {
                COL_SURFACE
            };
            let strip_bdr = if warn { COL_GOLD } else { COL_SURFACE };
            fill_round_rect(
                dc,
                self.s(18),
                self.s(110),
                self.s(276),
                self.s(128),
                self.s(5),
                strip_bg,
                strip_bdr,
            );
            let strip_txt = if warn {
                format!("! Win Mic: {} (click to fix)", w_info.summary())
            } else if w_info.probed {
                format!("✓ Win Mic: {}", w_info.summary())
            } else {
                "Checking Windows capture format...".to_string()
            };
            draw_text(
                dc,
                &strip_txt,
                self.s(23),
                self.s(110),
                self.s(273),
                self.s(128),
                self.fonts.tiny,
                if warn {
                    COL_GOLD
                } else if w_info.is_stereo_48k() {
                    COL_LIME
                } else {
                    COL_MUTED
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
                self.s(5),
                if rec_hov { COL_HOVER } else { COL_INSET },
                if rec_hov { COL_SKY } else { COL_BORDER },
            );
            draw_text(
                dc,
                "↻",
                self.s(279),
                self.s(110),
                self.s(302),
                self.s(128),
                self.fonts.bold,
                if rec_hov { COL_BRIGHT } else { COL_MUTED },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // --- 3-Tab Bar (y = 138..164) ---
        let tabs = [
            (Tab::Main, "Main", 12, 108),
            (Tab::Dsp, "DSP", 112, 208),
            (Tab::Codec, "Codec", 212, 308),
        ];
        for (t, lbl, l, r) in tabs {
            let active = self.tab == t;
            let hov = self.hover == HitZone::TabBtn(t);
            let bg = if active {
                COL_SKY
            } else if hov {
                COL_HOVER
            } else {
                COL_SURFACE
            };
            let bdr = if active { COL_SKY } else { COL_BORDER };
            unsafe {
                fill_round_rect(dc, self.s(l), self.s(138), self.s(r), self.s(164), self.s(6), bg, bdr);
                draw_text(
                    dc,
                    lbl,
                    self.s(l),
                    self.s(138),
                    self.s(r),
                    self.s(164),
                    self.fonts.bold,
                    if active { COL_BG } else { COL_TEXT },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        match self.tab {
            Tab::Main => unsafe { self.paint_tab_main(dc) },
            Tab::Dsp => unsafe { self.paint_tab_dsp(dc) },
            Tab::Codec => unsafe { self.paint_tab_codec(dc) },
        }

        unsafe { self.paint_footer(dc) };
    }

    unsafe fn paint_tab_main(&self, dc: HDC) {
        // --- Master Stereo Card (y = 170..208) ---
        unsafe {
            let m_bg = if self.hover == HitZone::MasterToggle {
                COL_HOVER
            } else {
                COL_SURFACE
            };
            let m_bdr = if self.cfg.enabled { COL_SKY } else { COL_BORDER };
            fill_round_rect(
                dc,
                self.s(12),
                self.s(170),
                self.s(308),
                self.s(208),
                self.s(8),
                m_bg,
                m_bdr,
            );
            draw_text(
                dc,
                "Stereo Microphone",
                self.s(22),
                self.s(173),
                self.s(244),
                self.s(190),
                self.fonts.bold,
                COL_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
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
            draw_text(
                dc,
                &sub_line,
                self.s(22),
                self.s(189),
                self.s(244),
                self.s(205),
                self.fonts.small,
                if self.master_dirty {
                    COL_GOLD
                } else {
                    COL_MUTED
                },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_switch(dc, self.s(262), self.s(179), self.cfg.enabled);
        }

        // --- Profiles Card (y = 214..264) ---
        let detected = AudioProfile::detect(&self.cfg);
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(214),
                self.s(308),
                self.s(264),
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
            );
            draw_text(
                dc,
                "Profiles",
                self.s(20),
                self.s(218),
                self.s(160),
                self.s(233),
                self.fonts.bold,
                COL_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                detected.map(|p| p.label()).unwrap_or("Custom"),
                self.s(180),
                self.s(218),
                self.s(300),
                self.s(233),
                self.fonts.mono_tiny,
                if detected.is_some() {
                    COL_PURPLE
                } else {
                    COL_MUTED
                },
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        let pw = 66;
        let pgap = 5;
        for (i, &prof) in AudioProfile::ALL.iter().enumerate() {
            let bx = 20 + (i as i32) * (pw + pgap);
            let active = detected == Some(prof);
            let hov = self.hover == HitZone::ProfileBtn(i);
            let act_col = if prof == AudioProfile::Boost {
                COL_ROSE
            } else {
                COL_PURPLE
            };
            let bg = if active {
                act_col
            } else if hov {
                COL_HOVER
            } else {
                COL_INSET
            };
            let bdr = if active { act_col } else { COL_BORDER };
            unsafe {
                fill_round_rect(
                    dc,
                    self.s(bx),
                    self.s(236),
                    self.s(bx + pw),
                    self.s(258),
                    self.s(5),
                    bg,
                    bdr,
                );
                draw_text(
                    dc,
                    prof.label(),
                    self.s(bx),
                    self.s(236),
                    self.s(bx + pw),
                    self.s(258),
                    self.fonts.bold,
                    if active { COL_BG } else { COL_TEXT },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        // --- Volume Booster Card (y = 270..364) ---
        let gain_text = if self.cfg.gain_db > 0 {
            format!("+{} dB", self.cfg.gain_db)
        } else {
            format!("{} dB", self.cfg.gain_db)
        };
        let gain_col = if self.cfg.gain_db > 15 {
            COL_ROSE
        } else if self.cfg.gain_db > 0 {
            COL_LIME
        } else {
            COL_SKY
        };
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(270),
                self.s(308),
                self.s(364),
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
            );
            draw_text(
                dc,
                "Volume Booster",
                self.s(20),
                self.s(276),
                self.s(124),
                self.s(294),
                self.fonts.bold,
                COL_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            // Soft / Hard Clip pill
            let hc_hov = self.hover == HitZone::HardClipToggle;
            let hc_bg = if self.cfg.hard_clip {
                COL_ROSE
            } else if hc_hov {
                COL_HOVER
            } else {
                COL_INSET
            };
            let hc_bdr = if self.cfg.hard_clip {
                COL_ROSE
            } else {
                COL_BORDER
            };
            fill_round_rect(
                dc,
                self.s(126),
                self.s(276),
                self.s(184),
                self.s(294),
                self.s(5),
                hc_bg,
                hc_bdr,
            );
            draw_text(
                dc,
                if self.cfg.hard_clip { "HARD" } else { "SOFT" },
                self.s(126),
                self.s(276),
                self.s(184),
                self.s(294),
                self.fonts.mono_tiny,
                if self.cfg.hard_clip {
                    COL_BG
                } else {
                    COL_MUTED
                },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if self.telemetry.clipping {
                fill_round_rect(
                    dc,
                    self.s(190),
                    self.s(278),
                    self.s(236),
                    self.s(292),
                    self.s(4),
                    COL_INSET,
                    COL_ROSE,
                );
                draw_text(
                    dc,
                    if self.cfg.hard_clip { "CLIP" } else { "LIMIT" },
                    self.s(190),
                    self.s(278),
                    self.s(236),
                    self.s(292),
                    self.fonts.mono_tiny,
                    COL_ROSE,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
            draw_text(
                dc,
                &gain_text,
                self.s(238),
                self.s(276),
                self.s(300),
                self.s(294),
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
            let act_col = if db > 15 {
                COL_ROSE
            } else if db > 0 {
                COL_LIME
            } else {
                COL_SKY
            };
            let fill = if active {
                act_col
            } else if hovered {
                COL_HOVER
            } else {
                COL_INSET
            };
            let bdr = if active { act_col } else { COL_BORDER };
            unsafe {
                fill_round_rect(
                    dc,
                    self.s(bx),
                    self.s(302),
                    self.s(bx + btn_w),
                    self.s(324),
                    self.s(5),
                    fill,
                    bdr,
                );
                draw_text(
                    dc,
                    lbl,
                    self.s(bx),
                    self.s(302),
                    self.s(bx + btn_w),
                    self.s(324),
                    self.fonts.bold,
                    if active { COL_BG } else { COL_TEXT },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }

        unsafe {
            self.paint_slider_bar(
                dc,
                24,
                296,
                344,
                (self.cfg.gain_db - MIN_GAIN_DB) as f32 / (MAX_GAIN_DB - MIN_GAIN_DB) as f32,
                (0 - MIN_GAIN_DB) as f32 / (MAX_GAIN_DB - MIN_GAIN_DB) as f32,
                gain_col,
            );
        }

        // --- Global Hotkeys Quick Card (y = 370..468) ---
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(370),
                self.s(308),
                self.s(468),
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
            );
            draw_text(
                dc,
                "Global Hotkeys",
                self.s(20),
                self.s(374),
                self.s(200),
                self.s(390),
                self.fonts.bold,
                COL_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let rows = [
                ("Alt+Shift+S", "Show / hide overlay"),
                ("Alt+Shift+T", "Toggle stereo ON / OFF"),
                ("Alt+Shift+B", "Toggle gain boost"),
                ("Alt+Shift+P", "Cycle audio profile"),
            ];
            for (i, (key, desc)) in rows.iter().enumerate() {
                let ry = 392 + (i as i32) * 18;
                draw_text(
                    dc,
                    key,
                    self.s(20),
                    self.s(ry),
                    self.s(110),
                    self.s(ry + 17),
                    self.fonts.mono_tiny,
                    COL_SKY,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                draw_text(
                    dc,
                    desc,
                    self.s(112),
                    self.s(ry),
                    self.s(300),
                    self.s(ry + 17),
                    self.fonts.small,
                    COL_MUTED,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }
    }

    unsafe fn paint_tab_dsp(&self, dc: HDC) {
        // --- Spatial Card (y = 170..268) ---
        unsafe {
            fill_round_rect(
                dc,
                self.s(12),
                self.s(170),
                self.s(308),
                self.s(268),
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
            );
            draw_text(
                dc,
                "Stereo Spatializer",
                self.s(20),
                self.s(175),
                self.s(200),
                self.s(192),
                self.fonts.bold,
                COL_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            // Swap L/R toggle pill
            let sw_hov = self.hover == HitZone::SwapLrToggle;
            let sw_bg = if self.cfg.swap_lr {
                COL_PURPLE
            } else if sw_hov {
                COL_HOVER
            } else {
                COL_INSET
            };
            fill_round_rect(
                dc,
                self.s(234),
                self.s(175),
                self.s(300),
                self.s(193),
                self.s(5),
                sw_bg,
                if self.cfg.swap_lr {
                    COL_PURPLE
                } else {
                    COL_BORDER
                },
            );
            draw_text(
                dc,
                "Swap L/R",
                self.s(234),
                self.s(175),
                self.s(300),
                self.s(193),
                self.fonts.tiny,
                if self.cfg.swap_lr { COL_BG } else { COL_TEXT },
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
                COL_TEXT,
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
                    COL_GOLD
                } else {
                    COL_SKY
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
                COL_BRIGHT,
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
                COL_TEXT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_slider_bar(
                dc,
                82,
                252,
                225,
                (self.cfg.balance + 100) as f32 / 200.0,
                0.5,
                COL_PURPLE,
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
                COL_BRIGHT,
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
                COL_TEXT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let hw = 44;
            let hgap = 4;
            for (i, (&ms, &lbl)) in HAAS_PRESETS.iter().zip(HAAS_LABELS.iter()).enumerate() {
                let bx = 66 + (i as i32) * (hw + hgap);
                let active = self.cfg.haas_ms == ms;
                let hov = self.hover == HitZone::HaasPreset(i);
                let bg = if active {
                    if ms == 0 { COL_SKY } else { COL_LIME }
                } else if hov {
                    COL_HOVER
                } else {
                    COL_INSET
                };
                let bdr = if active { bg } else { COL_BORDER };
                fill_round_rect(
                    dc,
                    self.s(bx),
                    self.s(240),
                    self.s(bx + hw),
                    self.s(260),
                    self.s(5),
                    bg,
                    bdr,
                );
                draw_text(
                    dc,
                    lbl,
                    self.s(bx),
                    self.s(240),
                    self.s(bx + hw),
                    self.s(260),
                    self.fonts.tiny,
                    if active { COL_BG } else { COL_TEXT },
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
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
            );
            draw_text(
                dc,
                "3-Band EQ",
                self.s(20),
                self.s(279),
                self.s(200),
                self.s(296),
                self.fonts.bold,
                COL_BRIGHT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let rst_hov = self.hover == HitZone::EqResetBtn;
            fill_round_rect(
                dc,
                self.s(252),
                self.s(279),
                self.s(300),
                self.s(297),
                self.s(5),
                if rst_hov { COL_HOVER } else { COL_INSET },
                if rst_hov { COL_SKY } else { COL_BORDER },
            );
            draw_text(
                dc,
                "Reset",
                self.s(252),
                self.s(279),
                self.s(300),
                self.s(297),
                self.fonts.tiny,
                COL_TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let eq_rows = [
                ("Bass", self.cfg.eq_bass_db, 301, COL_ROSE),
                ("Mid", self.cfg.eq_mid_db, 323, COL_GOLD),
                ("Treble", self.cfg.eq_treble_db, 345, COL_SKY),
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
                    COL_TEXT,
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
                    if db == 0 { COL_MUTED } else { COL_BRIGHT },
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
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
            );
            draw_text(
                dc,
                "Dynamics & Gate",
                self.s(20),
                self.s(382),
                self.s(220),
                self.s(398),
                self.fonts.bold,
                COL_BRIGHT,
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
                    COL_PURPLE,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            let dyn_btns = [
                (HitZone::HpfToggle, "HPF 80Hz", self.cfg.hpf_enabled, 20, 110, COL_LIME),
                (HitZone::CompToggle, "Compress", self.cfg.compressor, 115, 205, COL_SKY),
                (HitZone::HardClipToggle, "Hard Clip", self.cfg.hard_clip, 210, 300, COL_ROSE),
            ];
            for (hz, lbl, on, l, r, col) in dyn_btns {
                let hov = self.hover == hz;
                let bg = if on {
                    col
                } else if hov {
                    COL_HOVER
                } else {
                    COL_INSET
                };
                let bdr = if on { col } else { COL_BORDER };
                fill_round_rect(
                    dc,
                    self.s(l),
                    self.s(404),
                    self.s(r),
                    self.s(426),
                    self.s(5),
                    bg,
                    bdr,
                );
                draw_text(
                    dc,
                    lbl,
                    self.s(l),
                    self.s(404),
                    self.s(r),
                    self.s(426),
                    self.fonts.bold,
                    if on { COL_BG } else { COL_TEXT },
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
                COL_TEXT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            let gw = 44;
            let ggap = 4;
            for (i, (&db, &lbl)) in GATE_PRESETS.iter().zip(GATE_LABELS.iter()).enumerate() {
                let bx = 66 + (i as i32) * (gw + ggap);
                let active = self.cfg.gate_db == db;
                let hov = self.hover == HitZone::GatePreset(i);
                let bg = if active {
                    if db == GATE_OFF_DB { COL_SKY } else { COL_PURPLE }
                } else if hov {
                    COL_HOVER
                } else {
                    COL_INSET
                };
                let bdr = if active { bg } else { COL_BORDER };
                fill_round_rect(
                    dc,
                    self.s(bx),
                    self.s(438),
                    self.s(bx + gw),
                    self.s(458),
                    self.s(5),
                    bg,
                    bdr,
                );
                draw_text(
                    dc,
                    lbl,
                    self.s(bx),
                    self.s(438),
                    self.s(bx + gw),
                    self.s(458),
                    self.fonts.tiny,
                    if active { COL_BG } else { COL_TEXT },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }
        }
    }

    unsafe fn paint_tab_codec(&self, dc: HDC) {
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
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
            );
            draw_text(
                dc,
                "Voice Bitrate",
                self.s(20),
                self.s(174),
                self.s(146),
                self.s(190),
                self.fonts.bold,
                COL_BRIGHT,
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
                COL_SKY,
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
                    COL_SKY
                } else if hov {
                    COL_HOVER
                } else {
                    COL_INSET
                };
                let bdr = if active || hov { COL_SKY } else { COL_BORDER };
                let fg = if active { COL_INSET } else { COL_TEXT };
                fill_round_rect(
                    dc,
                    self.s(bx),
                    self.s(194),
                    self.s(bx + bw),
                    self.s(216),
                    self.s(5),
                    bg,
                    bdr,
                );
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
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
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
                        COL_HOVER,
                        COL_HOVER,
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
                    if on { COL_LIME } else { COL_SUBTLE },
                );
                draw_text(
                    dc,
                    lbl,
                    self.s(34),
                    self.s(ry),
                    self.s(252),
                    self.s(ry + 18),
                    self.fonts.reg,
                    if on { COL_BRIGHT } else { COL_MUTED },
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
                    if on { COL_SKY } else { COL_SUBTLE },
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
                self.s(8),
                COL_SURFACE,
                COL_BORDER,
            );

            let snd_hov = self.hover == HitZone::OpenSoundBtn;
            fill_round_rect(
                dc,
                self.s(18),
                self.s(406),
                self.s(108),
                self.s(432),
                self.s(6),
                if snd_hov { COL_HOVER } else { COL_INSET },
                if snd_hov { COL_SKY } else { COL_BORDER },
            );
            draw_text(
                dc,
                "Sound",
                self.s(18),
                self.s(406),
                self.s(108),
                self.s(432),
                self.fonts.bold,
                COL_TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let chk_mic_hov = self.hover == HitZone::WasapiRecheck;
            fill_round_rect(
                dc,
                self.s(114),
                self.s(406),
                self.s(204),
                self.s(432),
                self.s(6),
                if chk_mic_hov { COL_HOVER } else { COL_INSET },
                if chk_mic_hov { COL_SKY } else { COL_BORDER },
            );
            draw_text(
                dc,
                "Recheck Mic",
                self.s(114),
                self.s(406),
                self.s(204),
                self.s(432),
                self.fonts.bold,
                COL_TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let upd_hov = self.hover == HitZone::CheckUpdateBtn;
            fill_round_rect(
                dc,
                self.s(210),
                self.s(406),
                self.s(302),
                self.s(432),
                self.s(6),
                if upd_hov { COL_HOVER } else { COL_INSET },
                if upd_hov { COL_SKY } else { COL_BORDER },
            );
            draw_text(
                dc,
                if checking { "Checking..." } else { "Updates" },
                self.s(210),
                self.s(406),
                self.s(302),
                self.s(432),
                self.fonts.bold,
                COL_BRIGHT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );

            let st_txt = if upd_msg.is_empty() {
                format!("Installed v{} · Right-click bitrate for finer steps", updater::APP_VERSION)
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
                COL_MUTED,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_footer(&self, dc: HDC) {
        let link_hovered = self.hover == HitZone::CreditsLink;
        unsafe {
            draw_text(
                dc,
                "by 99f9 · github.com/99f9",
                self.s(12),
                self.s(476),
                self.s(308),
                self.s(494),
                if link_hovered {
                    self.fonts.bold_underline
                } else {
                    self.fonts.bold
                },
                if link_hovered { COL_ROSE } else { COL_PURPLE },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                &format!(
                    "v{} · Alt+Shift+S hide/show · Drag header",
                    updater::APP_VERSION
                ),
                self.s(12),
                self.s(494),
                self.s(308),
                self.s(511),
                self.fonts.small,
                COL_SUBTLE,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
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
                COL_INSET,
                COL_INSET,
            );
            fill_rect(
                dc,
                zx,
                ty - self.s(4),
                zx + self.s(1).max(1),
                ty + self.s(5),
                COL_BORDER,
            );
            let (fl, fr) = if tx >= zx { (zx, tx) } else { (tx, zx) };
            if fr - fl >= 2 {
                fill_round_rect(dc, fl, ty - th / 2, fr, ty + th / 2 + 1, th, col, col);
            }
            fill_circle(dc, tx - thumb_r, ty - thumb_r, thumb_r * 2, COL_BRIGHT);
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
        unsafe { fill_round_rect(dc, x, y, x + w, y + h, h, COL_INSET, COL_INSET) };
        let fill_w = ((w as f32) * level.clamp(0.0, 1.0)) as i32;
        if fill_w >= 2 {
            let col = if level > 0.92 {
                COL_ROSE
            } else if level > 0.74 {
                COL_GOLD
            } else {
                base_col
            };
            unsafe { fill_round_rect(dc, x, y, x + fill_w.min(w), y + h, h, col, col) };
        }
        if peak_hold > 0.03 && w >= 60 {
            let px = x + (((w - 2) as f32) * peak_hold.clamp(0.0, 1.0)) as i32;
            let pcol = if peak_hold > 0.92 {
                COL_ROSE
            } else {
                COL_BRIGHT
            };
            unsafe { fill_rect(dc, px, y, px + self.s(2).max(2), y + h, pcol) };
        }
    }

    unsafe fn paint_switch(&self, dc: HDC, x: i32, y: i32, on: bool) {
        let sw = self.s(36);
        let sh = self.s(20);
        let track = if on { COL_LIME } else { COL_TRACK_OFF };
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
        let border = COL_BORDER;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border as *const COLORREF) as *const c_void,
            core::mem::size_of::<COLORREF>() as DWORD,
        );
    }

    let state = Box::new(unsafe { UiState::new(hwnd) });
    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let mods = MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        let _ = RegisterHotKey(hwnd, HOTKEY_TOGGLE_UI, mods, b'S' as UINT);
        let _ = RegisterHotKey(hwnd, HOTKEY_TOGGLE_STEREO, mods, b'T' as UINT);
        let _ = RegisterHotKey(hwnd, HOTKEY_TOGGLE_BOOST, mods, b'B' as UINT);
        let _ = RegisterHotKey(hwnd, HOTKEY_CYCLE_PROFILE, mods, b'P' as UINT);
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
        WM_LBUTTONUP => {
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

                if state.tab == Tab::Main && in_rect(lx, ly, 12, 270, 308, 364) {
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
                if matches!(hit, HitZone::BitratePreset(_)) {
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
                UnregisterHotKey(hwnd, HOTKEY_TOGGLE_STEREO);
                UnregisterHotKey(hwnd, HOTKEY_TOGGLE_BOOST);
                UnregisterHotKey(hwnd, HOTKEY_CYCLE_PROFILE);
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
    unsafe {
        let old_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let old_pen = SelectObject(dc, GetStockObject(DC_PEN));
        SetDCBrushColor(dc, fill);
        SetDCPenColor(dc, border);
        RoundRect(dc, l, t, r, b, radius, radius);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
    }
}

unsafe fn fill_circle(dc: HDC, x: i32, y: i32, d: i32, color: COLORREF) {
    unsafe {
        let old_brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        SetDCBrushColor(dc, color);
        Ellipse(dc, x, y, x + d + 1, y + d + 1);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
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
