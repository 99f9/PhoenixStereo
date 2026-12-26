//! Zero-dependency Windows WASAPI default microphone format inspector.
//!
//! Queries the default Windows Capture device's shared-mode mix format (`nChannels`,
//! `nSamplesPerSec`, `wBitsPerSample`) via COM (`IMMDeviceEnumerator` -> `IAudioClient::GetMixFormat`)
//! so Phoenix Stereo can warn users right inside the UI if Windows is still set to 1ch Mono or 44.1 kHz.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::win32::{CreateThread, CloseHandle, DWORD};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WasapiMicInfo {
    pub probed: bool,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
}

#[allow(dead_code)]
impl WasapiMicInfo {
    /// Returns `true` if Windows' default capture device is configured for >=2 channels at 48 kHz.
    pub fn is_stereo_48k(&self) -> bool {
        self.probed && self.channels >= 2 && self.sample_rate == 48_000
    }

    pub fn needs_warning(&self) -> bool {
        self.probed && (self.channels < 2 || self.sample_rate != 48_000)
    }

    pub fn summary(&self) -> String {
        if !self.probed {
            return "Windows mic: checking...".into();
        }
        let ch_lbl = if self.channels == 1 {
            "1ch MONO".to_string()
        } else {
            format!("{}ch ST", self.channels)
        };
        let sr_khz = if self.sample_rate % 1000 == 0 {
            format!("{} kHz", self.sample_rate / 1000)
        } else {
            format!("{:.1} kHz", (self.sample_rate as f32) / 1000.0)
        };
        format!("{ch_lbl} · {sr_khz} · {}b", self.bits_per_sample)
    }
}

static PROBED: AtomicBool = AtomicBool::new(false);
static PROBING: AtomicBool = AtomicBool::new(false);
static MIC_CHANNELS: AtomicU32 = AtomicU32::new(0);
static MIC_SAMPLE_RATE: AtomicU32 = AtomicU32::new(0);
static MIC_BITS: AtomicU32 = AtomicU32::new(0);

pub fn snapshot() -> WasapiMicInfo {
    WasapiMicInfo {
        probed: PROBED.load(Ordering::Acquire),
        channels: MIC_CHANNELS.load(Ordering::Relaxed) as u16,
        sample_rate: MIC_SAMPLE_RATE.load(Ordering::Relaxed),
        bits_per_sample: MIC_BITS.load(Ordering::Relaxed) as u16,
    }
}

pub fn trigger_probe_async() {
    if PROBING.swap(true, Ordering::AcqRel) {
        return;
    }
    unsafe {
        let h = CreateThread(
            ptr::null_mut(),
            0,
            probe_thread,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
        );
        if !h.is_null() {
            CloseHandle(h);
        } else {
            PROBING.store(false, Ordering::Release);
        }
    }
}

unsafe extern "system" fn probe_thread(_: *mut c_void) -> DWORD {
    if let Some((ch, sr, bits)) = unsafe { query_default_capture_format() } {
        MIC_CHANNELS.store(ch as u32, Ordering::Relaxed);
        MIC_SAMPLE_RATE.store(sr, Ordering::Relaxed);
        MIC_BITS.store(bits as u32, Ordering::Relaxed);
        PROBED.store(true, Ordering::Release);
        crate::log_line(&format!(
            "WASAPI default capture device: {ch}ch @ {sr} Hz ({bits}-bit)"
        ));
    }
    PROBING.store(false, Ordering::Release);
    0
}

// ---------------------------------------------------------------------------
// Minimal Raw COM FFI for WASAPI (`ole32.dll`)
// ---------------------------------------------------------------------------

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid {
    data1: 0xBCDE0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};

const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid {
    data1: 0xA95664D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};

const IID_IAUDIO_CLIENT: Guid = Guid {
    data1: 0x1CB9AD4C,
    data2: 0xDBFA,
    data3: 0x4C32,
    data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};

const CLSCTX_ALL: u32 = 0x17;
const COINIT_MULTITHREADED: u32 = 0x0;
const E_CAPTURE: u32 = 1;
const E_CONSOLE: u32 = 0;

#[repr(C)]
struct WaveFormatEx {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32;
    fn CoTaskMemFree(pv: *mut c_void);
}

#[inline]
unsafe fn com_release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    let vtbl = unsafe { *(obj as *const *const usize) };
    let release: unsafe extern "system" fn(*mut c_void) -> u32 =
        unsafe { core::mem::transmute(*vtbl.add(2)) };
    unsafe { release(obj) };
}

unsafe fn query_default_capture_format() -> Option<(u16, u32, u16)> {
    let hr_init = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) };
    // S_OK (0) or S_FALSE (1) means we must call CoUninitialize; RPC_E_CHANGED_MODE (0x80010106) means already initialized.
    let need_uninit = hr_init == 0 || hr_init == 1;
    if hr_init < 0 && hr_init != -2147417850 {
        return None;
    }

    let mut result = None;

    let mut enumerator: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            ptr::null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enumerator,
        )
    };
    if hr >= 0 && !enumerator.is_null() {
        let enum_vtbl = unsafe { *(enumerator as *const *const usize) };
        let get_default: unsafe extern "system" fn(
            *mut c_void,
            u32,
            u32,
            *mut *mut c_void,
        ) -> i32 = unsafe { core::mem::transmute(*enum_vtbl.add(4)) };

        let mut device: *mut c_void = ptr::null_mut();
        if unsafe { get_default(enumerator, E_CAPTURE, E_CONSOLE, &mut device) } >= 0
            && !device.is_null()
        {
            let dev_vtbl = unsafe { *(device as *const *const usize) };
            let activate: unsafe extern "system" fn(
                *mut c_void,
                *const Guid,
                u32,
                *mut c_void,
                *mut *mut c_void,
            ) -> i32 = unsafe { core::mem::transmute(*dev_vtbl.add(3)) };

            let mut audio_client: *mut c_void = ptr::null_mut();
            if unsafe {
                activate(
                    device,
                    &IID_IAUDIO_CLIENT,
                    CLSCTX_ALL,
                    ptr::null_mut(),
                    &mut audio_client,
                )
            } >= 0
                && !audio_client.is_null()
            {
                let ac_vtbl = unsafe { *(audio_client as *const *const usize) };
                let get_mix_format: unsafe extern "system" fn(
                    *mut c_void,
                    *mut *mut WaveFormatEx,
                ) -> i32 = unsafe { core::mem::transmute(*ac_vtbl.add(8)) };

                let mut fmt: *mut WaveFormatEx = ptr::null_mut();
                if unsafe { get_mix_format(audio_client, &mut fmt) } >= 0 && !fmt.is_null() {
                    let ch = unsafe { (*fmt).n_channels };
                    let sr = unsafe { (*fmt).n_samples_per_sec };
                    let bits = unsafe { (*fmt).w_bits_per_sample };
                    if ch > 0 && sr >= 8_000 {
                        result = Some((ch, sr, bits));
                    }
                    unsafe { CoTaskMemFree(fmt as *mut c_void) };
                }
                unsafe { com_release(audio_client) };
            }
            unsafe { com_release(device) };
        }
        unsafe { com_release(enumerator) };
    }

    if need_uninit {
        unsafe { CoUninitialize() };
    }
    result
}
