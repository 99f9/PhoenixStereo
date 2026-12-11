//! Native Tokyo-Night docked overlay UI for `phoenix_stereo_hook.dll`.
//!
//! Runs on a dedicated Win32 GUI thread inside `Discord.exe` as a non-activating popup
//! owned by Discord Phoenix's main window (`GWLP_HWNDPARENT`):
//!   - Midnight indigo Tokyo Night aesthetic with a 3-stop neon top accent stripe
//!   - Live L/R stereo meters, fixed 510 kbps Opus readout, built-in dB volume booster
//!   - Collapses to a compact status pill, or hides completely via `Alt+Shift+S`
//!   - Clickable credits link (`by 99f9 · github.com/99f9`)

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use phoenix_stereo_shared::{
    updater::{UpdateImportance, UpdateInfo},
    StereoConfig, MAX_GAIN_DB, MIN_GAIN_DB,
};

use crate::win32::*;

// ---------------------------------------------------------------------------
// Public interface & telemetry snapshot
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
pub struct TelemetrySnapshot {
    pub active: bool,
    pub clipping: bool,
    pub true_stereo: bool,
    pub capture_ch: u32,
    pub frame_bytes: u32,
    pub toc: u8,
    pub peak_l: f32,
    pub peak_r: f32,
    pub apm_restored: u64,
    pub hooks_active: u32,
    pub hooks_total: u32,
    pub waiting_media: bool,
    pub hook_conflict: bool,
    pub encoder_epoch: u64,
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
const HOTKEY_TOGGLE_ID: i32 = 0x5354; // Alt+Shift+S

const PILL_W: i32 = 180;
const PILL_H: i32 = 32;
const PANEL_W: i32 = 320;
const PANEL_H: i32 = 468;

const GAIN_PRESETS: [i16; 5] = [0, 6, 12, 18, 24];
const GAIN_LABELS: [&str; 5] = ["0 dB", "+6 dB", "+12 dB", "+18 dB", "+24 dB"];

const TOGGLE_LABELS: [&str; 7] = [
    "CBR (Constant Bitrate)",
    "Force CELT Only",
    "Music Signal Tuning",
    "Fullband (20 kHz)",
    "Disable DTX (No Cutouts)",
    "Max Precision (C10 · 24-bit)",
    "APM Stereo Guard",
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
// Hit-testing & UI state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitZone {
    None,
    PillBody,
    HeaderDrag,
    BtnMinimize,
    BtnHide,
    MasterToggle,
    GainPreset(usize),
    GainSlider,
    Toggle(usize),
    CreditsLink,
    UpdateOpenBtn,
    UpdateDismissBtn,
    UpdateHeaderPill,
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

/// Persistent off-screen GDI backbuffer reused across repaints (zero per-frame allocations).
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
    telemetry: TelemetrySnapshot,
    meter_l: f32,
    meter_r: f32,
    peak_hold_l: f32,
    peak_hold_r: f32,
    user_hidden: bool,
    shown: bool,
    master_dirty: bool,
    slider_dirty: bool,
    telemetry_fast: bool,
    hover: HitZone,
    tracking_mouse: bool,
    dragging_window: bool,
    dragging_slider: bool,
    drag_moved: bool,
    drag_start_cursor: POINT,
    drag_start_offset_x: i32,
    drag_start_offset_y: i32,
    last_rect: RECT,
    last_active: bool,
    last_clipping: bool,
    last_true_stereo: bool,
    last_frame_bytes: u32,
    last_hooks_active: u32,
    last_waiting_media: bool,
    last_encoder_epoch: u64,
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
            telemetry: snap,
            meter_l: 0.0,
            meter_r: 0.0,
            peak_hold_l: 0.0,
            peak_hold_r: 0.0,
            user_hidden: false,
            shown: false,
            master_dirty: false,
            slider_dirty: false,
            telemetry_fast: false,
            hover: HitZone::None,
            tracking_mouse: false,
            dragging_window: false,
            dragging_slider: false,
            drag_moved: false,
            drag_start_cursor: POINT::default(),
            drag_start_offset_x: 0,
            drag_start_offset_y: 0,
            last_rect: RECT::default(),
            last_active: false,
            last_clipping: false,
            last_true_stereo: false,
            last_frame_bytes: 0,
            last_hooks_active: snap.hooks_active,
            last_waiting_media: snap.waiting_media,
            last_encoder_epoch: snap.encoder_epoch,
            update_info,
            update_screen,
            update_dismissed: false,
            update_auto_expanded,
            fonts,
            backbuf: BackBuffer::empty(),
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
        // When on main screen after dismissing update, clicking the header UPDATE pill re-opens the update screen
        if !self.update_screen && self.update_info.is_some() && in_rect(lx, ly, 156, 11, 248, 30) {
            return HitZone::UpdateHeaderPill;
        }
        if in_rect(lx, ly, 0, 0, PANEL_W, 40) {
            return HitZone::HeaderDrag;
        }

        // First-screen UPDATE AVAILABLE hit targets
        if self.update_screen && self.update_info.is_some() {
            if in_rect(lx, ly, 22, 294, 298, 336) {
                return HitZone::UpdateOpenBtn;
            }
            if !self.is_critical_update() && in_rect(lx, ly, 22, 346, 298, 382) {
                return HitZone::UpdateDismissBtn;
            }
            if in_rect(lx, ly, 64, 430, 256, 448) {
                return HitZone::CreditsLink;
            }
            return HitZone::None;
        }

        if in_rect(lx, ly, 12, 116, 308, 154) {
            return HitZone::MasterToggle;
        }

        // 5 Volume boost preset pills (x=20..300, y=192..214)
        let btn_w = 52;
        let btn_gap = 5;
        for i in 0..GAIN_PRESETS.len() {
            let bx = 20 + (i as i32) * (btn_w + btn_gap);
            if in_rect(lx, ly, bx, 192, bx + btn_w, 214) {
                return HitZone::GainPreset(i);
            }
        }

        // Volume boost slider
        if in_rect(lx, ly, 16, 218, 304, 242) {
            return HitZone::GainSlider;
        }

        // 7 Opus & DSP toggle rows
        for i in 0..TOGGLE_LABELS.len() {
            let ry = 254 + (i as i32) * 24;
            if in_rect(lx, ly, 12, ry, 308, ry + 24) {
                return HitZone::Toggle(i);
            }
        }

        // Clickable GitHub credits link
        if in_rect(lx, ly, 64, 430, 256, 448) {
            return HitZone::CreditsLink;
        }

        HitZone::None
    }

    fn set_gain_from_logical_x(&mut self, lx: i32, persist: bool) {
        let track_l = 24;
        let track_r = 296;
        let clamped = lx.clamp(track_l, track_r);
        let frac = (clamped - track_l) as f32 / (track_r - track_l) as f32;
        let raw = (MIN_GAIN_DB as f32) + frac * ((MAX_GAIN_DB - MIN_GAIN_DB) as f32);
        let db = (raw.round() as i16).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
        if self.cfg.gain_db != db {
            self.cfg.gain_db = db;
            if persist {
                self.commit_config();
            } else {
                // Live lock-free preview while dragging: zero disk writes, zero log spam.
                self.slider_dirty = true;
                crate::apply_gain_live(db);
            }
            unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
        }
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
                    if fast { 50 } else { 500 },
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

        // Per-monitor DPI tracking: rebuild fonts cleanly if Discord moves across DPI monitors.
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
        // Pick up async GitHub update result as soon as it arrives without mutating saved ui_minimized.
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

        // Auto-clear "Rejoin voice channel to apply" banner once a new OpusEncoder is created.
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

        let meter_changed = (next_l - self.meter_l).abs() > 0.008
            || (next_r - self.meter_r).abs() > 0.008
            || (next_hl - self.peak_hold_l).abs() > 0.008
            || (next_hr - self.peak_hold_r).abs() > 0.008;
        let state_changed = snap.active != self.last_active
            || snap.clipping != self.last_clipping
            || snap.true_stereo != self.last_true_stereo
            || snap.frame_bytes != self.last_frame_bytes
            || snap.hooks_active != self.last_hooks_active
            || snap.waiting_media != self.last_waiting_media;

        self.meter_l = if next_l < 0.004 { 0.0 } else { next_l };
        self.meter_r = if next_r < 0.004 { 0.0 } else { next_r };
        self.peak_hold_l = if next_hl < 0.004 { 0.0 } else { next_hl };
        self.peak_hold_r = if next_hr < 0.004 { 0.0 } else { next_hr };
        self.last_active = snap.active;
        self.last_clipping = snap.clipping;
        self.last_true_stereo = snap.true_stereo;
        self.last_frame_bytes = snap.frame_bytes;
        self.last_hooks_active = snap.hooks_active;
        self.last_waiting_media = snap.waiting_media;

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
            HitZone::MasterToggle => {
                self.cfg.enabled = !self.cfg.enabled;
                self.master_dirty = true;
                self.commit_config();
                unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
            }
            HitZone::GainPreset(idx) => {
                if let Some(&db) = GAIN_PRESETS.get(idx) {
                    self.cfg.gain_db = db;
                    self.commit_config();
                    unsafe { InvalidateRect(self.hwnd, core::ptr::null(), FALSE) };
                }
            }
            HitZone::Toggle(idx) => {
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
                            self.cfg.lsb_depth = 16;
                        } else {
                            self.cfg.complexity = 10;
                            self.cfg.lsb_depth = 24;
                        }
                    }
                    6 => self.cfg.apm_stereo_guard = !self.cfg.apm_stereo_guard,
                    _ => return,
                }
                self.commit_config();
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
        } else if self.telemetry.hooks_active > 0 && self.telemetry.hooks_active < self.telemetry.hooks_total {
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
            // Neon Tokyo accent bar across top of pill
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

        let label = if let Some(ref info) = self.update_info.as_ref().filter(|_| !self.update_dismissed) {
            format!("UPDATE · {}", info.latest_version)
        } else if !self.cfg.enabled {
            "STEREO · OFF".to_string()
        } else if self.cfg.gain_db != 0 {
            format!("STEREO · {:+}dB", self.cfg.gain_db)
        } else {
            "STEREO · 510k".to_string()
        };
        unsafe {
            draw_text(
                dc,
                &label,
                self.s(24),
                0,
                self.s(130),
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

        // Mini L/R live bars (Sky L + Purple R)
        let mx = self.s(132);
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
                self.s(158),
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

        // Frame & Tokyo Night header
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
            stroke_rect(dc, 0, 0, w - 1, h - 1, if is_critical { COL_ROSE } else { COL_BORDER });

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
                let min_bg = if self.hover == HitZone::BtnMinimize { COL_HOVER } else { COL_SURFACE };
                fill_round_rect(dc, self.s(258), self.s(9), self.s(282), self.s(33), self.s(6), min_bg, min_bg);
                draw_text(dc, "─", self.s(258), self.s(9), self.s(282), self.s(33), self.fonts.bold, COL_BRIGHT, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
            let hide_bg = if self.hover == HitZone::BtnHide { COL_ROSE } else { COL_SURFACE };
            fill_round_rect(dc, self.s(286), self.s(9), self.s(310), self.s(33), self.s(6), hide_bg, hide_bg);
            draw_text(dc, "×", self.s(286), self.s(8), self.s(310), self.s(33), self.fonts.title, COL_BRIGHT, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        }

        // --- Hero Update Badge & Title (y = 50..136) ---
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
                if is_critical { "CRITICAL UPDATE" } else { "UPDATE AVAILABLE" },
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

        // --- Version Comparison Card: Old vs New (y = 144..224) ---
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

            // Old (current) version box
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

            // Center arrow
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

            // New (latest) version box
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

        // --- Short Release Message Card from GitHub `[...]` tag (y = 232..284) ---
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
                    if is_critical { "REQUIRED NOTICE" } else { "WHAT'S NEW" },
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

        // --- Primary CTA Button: Open Release on GitHub (y = 294..336) ---
        let open_hov = self.hover == HitZone::UpdateOpenBtn;
        let open_bg = if is_critical {
            if open_hov { COL_PURPLE } else { COL_ROSE }
        } else if open_hov {
            COL_PURPLE
        } else {
            COL_SKY
        };
        unsafe {
            fill_round_rect(
                dc,
                self.s(22),
                self.s(294),
                self.s(298),
                self.s(336),
                self.s(8),
                open_bg,
                open_bg,
            );
            draw_text(
                dc,
                "Open Release on GitHub  ↗",
                self.s(22),
                self.s(294),
                self.s(298),
                self.s(336),
                self.fonts.title,
                COL_BG,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // --- Secondary Area: Continue button (Recommended) OR Mandatory lock notice (Critical) (y = 346..382) ---
        unsafe {
            if is_critical {
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(346),
                    self.s(298),
                    self.s(382),
                    self.s(8),
                    COL_INSET,
                    COL_BORDER,
                );
                draw_text(
                    dc,
                    "Update required to continue using Phoenix Stereo",
                    self.s(26),
                    self.s(346),
                    self.s(294),
                    self.s(382),
                    self.fonts.small,
                    COL_GOLD,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            } else {
                let dis_hov = self.hover == HitZone::UpdateDismissBtn;
                fill_round_rect(
                    dc,
                    self.s(22),
                    self.s(346),
                    self.s(298),
                    self.s(382),
                    self.s(8),
                    if dis_hov { COL_HOVER } else { COL_SURFACE },
                    if dis_hov { COL_SKY } else { COL_BORDER },
                );
                draw_text(
                    dc,
                    "Continue to Phoenix Stereo",
                    self.s(22),
                    self.s(346),
                    self.s(298),
                    self.s(382),
                    self.fonts.bold,
                    COL_BRIGHT,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            draw_text(
                dc,
                "Run update.bat or download the release zip to update",
                self.s(16),
                self.s(390),
                self.s(304),
                self.s(408),
                self.fonts.small,
                COL_SUBTLE,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }

        // --- Clickable Credits & Hint Footer (y = 430..464) ---
        let link_hovered = self.hover == HitZone::CreditsLink;
        unsafe {
            draw_text(
                dc,
                "by 99f9 · github.com/99f9",
                self.s(12),
                self.s(430),
                self.s(308),
                self.s(448),
                if link_hovered { self.fonts.bold_underline } else { self.fonts.bold },
                if link_hovered { COL_ROSE } else { COL_PURPLE },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "510k Stereo · Alt+Shift+S hide/show · Drag header",
                self.s(12),
                self.s(447),
                self.s(308),
                self.s(463),
                self.fonts.small,
                COL_SUBTLE,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
    }

    unsafe fn paint_panel(&self, dc: HDC, w: i32, h: i32) {
        unsafe {
            fill_rect(dc, 0, 0, w, h, COL_BG);
            fill_rect(dc, 0, 0, w, self.s(40), COL_SURFACE);
            // 3-stop Tokyo neon accent stripe
            fill_rect(dc, 0, 0, w / 3, self.s(2).max(2), COL_SKY);
            fill_rect(dc, w / 3, 0, (w * 2) / 3, self.s(2).max(2), COL_PURPLE);
            fill_rect(dc, (w * 2) / 3, 0, w, self.s(2).max(2), COL_ROSE);
            fill_rect(dc, 0, self.s(39), w, self.s(40), COL_BORDER);
            stroke_rect(dc, 0, 0, w - 1, h - 1, COL_BORDER);
        }

        let (dot_col, badge_txt) = self.status_info();

        // Header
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
            let pill_border = if self.update_info.is_some() { COL_ROSE } else { dot_col };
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

            let min_bg = if self.hover == HitZone::BtnMinimize { COL_HOVER } else { COL_SURFACE };
            let hide_bg = if self.hover == HitZone::BtnHide { COL_ROSE } else { COL_SURFACE };
            fill_round_rect(dc, self.s(258), self.s(9), self.s(282), self.s(33), self.s(6), min_bg, min_bg);
            draw_text(dc, "─", self.s(258), self.s(9), self.s(282), self.s(33), self.fonts.bold, COL_BRIGHT, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            fill_round_rect(dc, self.s(286), self.s(9), self.s(310), self.s(33), self.s(6), hide_bg, hide_bg);
            draw_text(dc, "×", self.s(286), self.s(8), self.s(310), self.s(33), self.fonts.title, COL_BRIGHT, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        }

        // --- Live Signal Card (y = 48..110) ---
        let codec_line = if self.telemetry.hook_conflict {
            "Leetcord already hooked audio (close one)".to_string()
        } else if self.telemetry.waiting_media {
            "Waiting for Discord voice engine to load...".to_string()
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
            let guard_tag = if self.telemetry.apm_restored > 0 { " · APM+" } else { "" };
            format!(
                "48 kHz · {ch}ch{} · 510k · {mode} {bw} · {}B{guard_tag}",
                if toc_st { " ST" } else { " MO" },
                self.telemetry.frame_bytes
            )
        } else if self.telemetry.hooks_active > 0 {
            format!(
                "{}/{} hooks armed · Join a voice channel",
                self.telemetry.hooks_active, self.telemetry.hooks_total
            )
        } else {
            "Join a voice channel for live stereo meters".to_string()
        };
        unsafe {
            fill_round_rect(dc, self.s(12), self.s(48), self.s(308), self.s(110), self.s(8), COL_SURFACE, COL_BORDER);
            draw_text(dc, &codec_line, self.s(20), self.s(53), self.s(300), self.s(70), self.fonts.small, if self.telemetry.hook_conflict { COL_ROSE } else if self.telemetry.active { COL_BRIGHT } else { COL_MUTED }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            draw_text(dc, "L", self.s(20), self.s(72), self.s(32), self.s(86), self.fonts.mono_tiny, COL_SKY, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            self.paint_bar(dc, self.s(34), self.s(75), self.s(264), self.s(7), self.meter_l, self.peak_hold_l, COL_SKY);
            draw_text(dc, "R", self.s(20), self.s(88), self.s(32), self.s(102), self.fonts.mono_tiny, COL_PURPLE, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            self.paint_bar(dc, self.s(34), self.s(91), self.s(264), self.s(7), self.meter_r, self.peak_hold_r, COL_PURPLE);
        }

        // --- Master Stereo Card (y = 116..154) ---
        unsafe {
            let m_bg = if self.hover == HitZone::MasterToggle { COL_HOVER } else { COL_SURFACE };
            let m_bdr = if self.cfg.enabled { COL_SKY } else { COL_BORDER };
            fill_round_rect(dc, self.s(12), self.s(116), self.s(308), self.s(154), self.s(8), m_bg, m_bdr);
            draw_text(dc, "Stereo Microphone", self.s(22), self.s(119), self.s(244), self.s(136), self.fonts.bold, COL_BRIGHT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            draw_text(
                dc,
                if self.master_dirty { "Rejoin voice channel to apply" } else { "2ch 510 kbps CELT pipeline" },
                self.s(22),
                self.s(135),
                self.s(244),
                self.s(151),
                self.fonts.small,
                if self.master_dirty { COL_GOLD } else { COL_MUTED },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            self.paint_switch(dc, self.s(262), self.s(125), self.cfg.enabled);
        }

        // --- Volume Booster Card (y = 162..244) ---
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
            fill_round_rect(dc, self.s(12), self.s(162), self.s(308), self.s(244), self.s(8), COL_SURFACE, COL_BORDER);
            draw_text(dc, "Volume Booster", self.s(20), self.s(168), self.s(160), self.s(186), self.fonts.bold, COL_BRIGHT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            if self.telemetry.clipping {
                fill_round_rect(dc, self.s(190), self.s(170), self.s(236), self.s(184), self.s(4), COL_INSET, COL_ROSE);
                draw_text(dc, "LIMIT", self.s(190), self.s(170), self.s(236), self.s(184), self.fonts.mono_tiny, COL_ROSE, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
            draw_text(dc, &gain_text, self.s(238), self.s(168), self.s(300), self.s(186), self.fonts.mono_bold, gain_col, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        }

        // 5 gain preset pills
        let btn_w = 52;
        let btn_gap = 5;
        for (i, (&db, &lbl)) in GAIN_PRESETS.iter().zip(GAIN_LABELS.iter()).enumerate() {
            let bx = 20 + (i as i32) * (btn_w + btn_gap);
            let active = self.cfg.gain_db == db;
            let hovered = self.hover == HitZone::GainPreset(i);
            let act_col = if db > 15 { COL_ROSE } else if db > 0 { COL_LIME } else { COL_SKY };
            let fill = if active { act_col } else if hovered { COL_HOVER } else { COL_INSET };
            let bdr = if active { act_col } else { COL_BORDER };
            unsafe {
                fill_round_rect(dc, self.s(bx), self.s(192), self.s(bx + btn_w), self.s(214), self.s(5), fill, bdr);
                draw_text(dc, lbl, self.s(bx), self.s(192), self.s(bx + btn_w), self.s(214), self.fonts.bold, if active { COL_BG } else { COL_TEXT }, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
        }

        // Gain slider (-12 dB .. +30 dB) with 0 dB center notch
        let track_l = self.s(24);
        let track_r = self.s(296);
        let track_y = self.s(229);
        let track_h = self.s(4).max(4);
        let range = (MAX_GAIN_DB - MIN_GAIN_DB) as f32;
        let zf = (0 - MIN_GAIN_DB) as f32 / range;
        let cf = (self.cfg.gain_db.clamp(MIN_GAIN_DB, MAX_GAIN_DB) - MIN_GAIN_DB) as f32 / range;
        let zx = track_l + ((track_r - track_l) as f32 * zf) as i32;
        let tx = track_l + ((track_r - track_l) as f32 * cf) as i32;
        let thumb_r = self.s(7);
        unsafe {
            fill_round_rect(dc, track_l, track_y - track_h / 2, track_r, track_y + track_h / 2 + 1, track_h, COL_INSET, COL_INSET);
            fill_rect(dc, zx, track_y - self.s(5), zx + self.s(2).max(1), track_y + self.s(6), COL_BORDER);
            let (fl, fr) = if tx >= zx { (zx, tx) } else { (tx, zx) };
            if fr - fl >= 2 {
                fill_round_rect(dc, fl, track_y - track_h / 2, fr, track_y + track_h / 2 + 1, track_h, gain_col, gain_col);
            }
            fill_circle(dc, tx - thumb_r, track_y - thumb_r, thumb_r * 2, COL_BRIGHT);
        }

        // --- Flat Tokyo Toggle List (y = 250..426) ---
        unsafe {
            fill_round_rect(dc, self.s(12), self.s(250), self.s(308), self.s(426), self.s(8), COL_SURFACE, COL_BORDER);
        }
        let values = [
            self.cfg.cbr,
            self.cfg.force_celt,
            self.cfg.music_signal,
            self.cfg.fullband,
            self.cfg.disable_dtx,
            self.cfg.complexity == 10 && self.cfg.lsb_depth == 24,
            self.cfg.apm_stereo_guard,
        ];
        for (i, (&lbl, &on)) in TOGGLE_LABELS.iter().zip(values.iter()).enumerate() {
            let ry = 254 + (i as i32) * 24;
            if self.hover == HitZone::Toggle(i) {
                unsafe { fill_round_rect(dc, self.s(15), self.s(ry), self.s(305), self.s(ry + 24), self.s(5), COL_HOVER, COL_HOVER) };
            }
            unsafe {
                fill_circle(dc, self.s(21), self.s(ry + 9), self.s(6), if on { COL_LIME } else { COL_SUBTLE });
                draw_text(dc, lbl, self.s(34), self.s(ry), self.s(252), self.s(ry + 24), self.fonts.reg, if on { COL_BRIGHT } else { COL_MUTED }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                draw_text(dc, if on { "ON" } else { "OFF" }, self.s(264), self.s(ry), self.s(300), self.s(ry + 24), self.fonts.mono_tiny, if on { COL_SKY } else { COL_SUBTLE }, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
        }

        // --- Clickable Credits & Hint Footer (y = 430..464) ---
        let link_hovered = self.hover == HitZone::CreditsLink;
        unsafe {
            draw_text(
                dc,
                "by 99f9 · github.com/99f9",
                self.s(12),
                self.s(430),
                self.s(308),
                self.s(448),
                if link_hovered { self.fonts.bold_underline } else { self.fonts.bold },
                if link_hovered { COL_ROSE } else { COL_PURPLE },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            draw_text(
                dc,
                "510k Stereo · Alt+Shift+S hide/show · Drag header",
                self.s(12),
                self.s(447),
                self.s(308),
                self.s(463),
                self.fonts.small,
                COL_SUBTLE,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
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
            let pcol = if peak_hold > 0.92 { COL_ROSE } else { COL_BRIGHT };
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
        let _ = RegisterHotKey(
            hwnd,
            HOTKEY_TOGGLE_ID,
            MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
            b'S' as UINT,
        );
        SetTimer(hwnd, TIMER_SYNC, 150, core::ptr::null());
        SetTimer(hwnd, TIMER_TELEMETRY, 500, core::ptr::null());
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
            if wparam as i32 == HOTKEY_TOGGLE_ID {
                state.user_hidden = !state.user_hidden;
                unsafe { state.sync_with_owner(true) };
            }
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

            if state.dragging_slider {
                state.set_gain_from_logical_x(lx, false);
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
                HitZone::GainSlider => {
                    if msg == WM_LBUTTONDBLCLK {
                        state.cfg.gain_db = 0;
                        state.commit_config();
                        unsafe { InvalidateRect(hwnd, core::ptr::null(), FALSE) };
                    } else {
                        state.dragging_slider = true;
                        unsafe { SetCapture(hwnd) };
                        state.set_gain_from_logical_x(lx, false);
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
            if state.dragging_slider {
                state.dragging_slider = false;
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
            if !state.is_minimized() && !(state.update_screen && state.update_info.is_some()) {
                let mut pt = POINT {
                    x: (lparam & 0xFFFF) as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
                };
                unsafe { ScreenToClient(hwnd, &mut pt) };
                let lx = state.to_logical(pt.x);
                let ly = state.to_logical(pt.y);
                if in_rect(lx, ly, 12, 162, 308, 244) {
                    let wheel_delta = ((wparam >> 16) & 0xFFFF) as i16;
                    let step = if (wparam & MK_SHIFT) != 0 { 3 } else { 1 };
                    let delta = if wheel_delta > 0 { step } else { -step };
                    state.adjust_gain_by(delta);
                }
            }
            0
        }
        WM_RBUTTONUP => {
            if state.is_minimized() {
                unsafe { state.handle_click(HitZone::BtnHide) };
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
                UnregisterHotKey(hwnd, HOTKEY_TOGGLE_ID);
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
