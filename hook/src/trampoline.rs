//! Minimal, thread-safe Win64 inline trampoline hooker.
//!
//! Uses a 14-byte `FF 25 00 00 00 00 <u64>` absolute indirect jump that clobbers
//! zero registers and requires no near-2GB trampoline allocation.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};
use crate::win32::*;

const JMP_ABS_LEN: usize = 14;

pub struct InlineHook {
    pub target: *mut u8,
    #[allow(dead_code)]
    pub trampoline: *mut u8,
    pub stolen_len: usize,
    pub original_bytes: [u8; 32],
}

unsafe impl Send for InlineHook {}
unsafe impl Sync for InlineHook {}

/// Maximum sibling threads tracked on the stack while patching code pages.
/// Fixed stack storage guarantees ZERO heap allocations after the first `SuspendThread`,
/// preventing NT heap-lock deadlocks when a frozen thread owns the process heap lock.
const MAX_FROZEN_THREADS: usize = 1024;

/// Suspends all other threads in the current process while we atomically patch code pages.
struct ThreadFreezeGuard {
    handles: [HANDLE; MAX_FROZEN_THREADS],
    count: usize,
}

impl ThreadFreezeGuard {
    unsafe fn freeze_others() -> Self {
        let mut handles = [ptr::null_mut(); MAX_FROZEN_THREADS];
        let mut count = 0usize;
        let pid = unsafe { GetCurrentProcessId() };
        let cur_tid = unsafe { GetCurrentThreadId() };
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return Self { handles, count };
        }

        let mut te = THREADENTRY32 {
            dwSize: core::mem::size_of::<THREADENTRY32>() as DWORD,
            cntUsage: 0,
            th32ThreadID: 0,
            th32OwnerProcessID: 0,
            tpBasePri: 0,
            tpDeltaPri: 0,
            dwFlags: 0,
        };

        let access_full = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_SET_CONTEXT;
        if unsafe { Thread32First(snap, &mut te) } != FALSE {
            loop {
                if te.th32OwnerProcessID == pid
                    && te.th32ThreadID != cur_tid
                    && count < MAX_FROZEN_THREADS
                {
                    let mut h = unsafe { OpenThread(access_full, FALSE, te.th32ThreadID) };
                    if h.is_null() {
                        h = unsafe { OpenThread(THREAD_SUSPEND_RESUME, FALSE, te.th32ThreadID) };
                    }
                    if !h.is_null() {
                        if unsafe { SuspendThread(h) } != u32::MAX {
                            handles[count] = h;
                            count += 1;
                        } else {
                            unsafe { CloseHandle(h) };
                        }
                    }
                }
                if unsafe { Thread32Next(snap, &mut te) } == FALSE {
                    break;
                }
            }
        }
        unsafe { CloseHandle(snap) };
        Self { handles, count }
    }

    /// Relocates any frozen thread whose `RIP` lies inside `[from_start, from_start + len)`
    /// to the equivalent instruction offset in `[to_start, to_start + len)` before resuming.
    unsafe fn relocate_rip(&self, from_start: usize, len: usize, to_start: usize) {
        let from_end = from_start.saturating_add(len);
        for &h in &self.handles[..self.count] {
            let mut ctx = CONTEXT64::zeroed();
            ctx.context_flags = CONTEXT_CONTROL;
            if unsafe { GetThreadContext(h, &mut ctx) } != FALSE {
                let rip = ctx.rip as usize;
                if rip >= from_start && rip < from_end {
                    ctx.rip = (to_start + (rip - from_start)) as u64;
                    let _ = unsafe { SetThreadContext(h, &ctx) };
                }
            }
        }
    }
}

impl Drop for ThreadFreezeGuard {
    fn drop(&mut self) {
        for &h in &self.handles[..self.count] {
            unsafe {
                ResumeThread(h);
                CloseHandle(h);
            }
        }
    }
}

fn write_abs_jmp(dst: *mut u8, dest_addr: usize) {
    unsafe {
        // FF 25 00 00 00 00 -> jmp qword ptr [rip + 0]
        *dst.add(0) = 0xFF;
        *dst.add(1) = 0x25;
        *dst.add(2) = 0x00;
        *dst.add(3) = 0x00;
        *dst.add(4) = 0x00;
        *dst.add(5) = 0x00;
        ptr::write_unaligned(dst.add(6) as *mut u64, dest_addr as u64);
    }
}

impl InlineHook {
    /// Installs an inline hook at `target` redirecting to `detour`.
    /// Publishes the trampoline address into `orig_slot` *before* patching `target`
    /// so concurrent callers can never observe a null original function pointer.
    /// `stolen_len` MUST be >= 14, end on an instruction boundary, and contain no RIP-relative operands.
    pub unsafe fn install(
        target: *mut u8,
        detour: usize,
        stolen_len: usize,
        orig_slot: &AtomicUsize,
    ) -> Result<Self, &'static str> {
        if target.is_null() || stolen_len < JMP_ABS_LEN || stolen_len > 32 {
            return Err("invalid hook parameters");
        }

        // 1. Allocate and build executable trampoline: [stolen prologue] + [jmp abs target+stolen_len]
        let tramp = unsafe {
            VirtualAlloc(
                ptr::null_mut(),
                64,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8
        };
        if tramp.is_null() {
            return Err("VirtualAlloc failed for trampoline");
        }

        let mut original_bytes = [0u8; 32];
        unsafe {
            ptr::copy_nonoverlapping(target, original_bytes.as_mut_ptr(), stolen_len);
            ptr::copy_nonoverlapping(target, tramp, stolen_len);
            write_abs_jmp(tramp.add(stolen_len), (target as usize) + stolen_len);

            let mut old_tramp_prot: DWORD = 0;
            VirtualProtect(
                tramp as *mut c_void,
                64,
                PAGE_EXECUTE_READ,
                &mut old_tramp_prot,
            );
            FlushInstructionCache(GetCurrentProcess(), tramp as *const c_void, 64);
        }

        // Publish trampoline before patching target so no thread can see a null pointer.
        orig_slot.store(tramp as usize, Ordering::Release);

        // 2. Suspend sibling threads and overwrite target prologue.
        let freeze = unsafe { ThreadFreezeGuard::freeze_others() };
        let mut old_prot: DWORD = 0;
        let ok = unsafe {
            VirtualProtect(
                target as *mut c_void,
                stolen_len,
                PAGE_EXECUTE_READWRITE,
                &mut old_prot,
            )
        };
        if ok == FALSE {
            orig_slot.store(0, Ordering::Release);
            drop(freeze);
            unsafe { VirtualFree(tramp as *mut c_void, 0, MEM_RELEASE) };
            return Err("VirtualProtect failed on target");
        }

        write_abs_jmp(target, detour);
        for i in JMP_ABS_LEN..stolen_len {
            unsafe { *target.add(i) = 0x90 }; // NOP pad
        }

        unsafe {
            let mut tmp: DWORD = 0;
            VirtualProtect(target as *mut c_void, stolen_len, old_prot, &mut tmp);
            FlushInstructionCache(GetCurrentProcess(), target as *const c_void, stolen_len);
            // Redirect any thread suspended mid-prologue onto the matching trampoline instruction.
            freeze.relocate_rip(target as usize, stolen_len, tramp as usize);
        }

        Ok(Self {
            target,
            trampoline: tramp,
            stolen_len,
            original_bytes,
        })
    }

    /// Restores the original prologue bytes.
    pub unsafe fn restore(&self) {
        let freeze = unsafe { ThreadFreezeGuard::freeze_others() };
        let mut old_prot: DWORD = 0;
        let ok = unsafe {
            VirtualProtect(
                self.target as *mut c_void,
                self.stolen_len,
                PAGE_EXECUTE_READWRITE,
                &mut old_prot,
            )
        };
        if ok != FALSE {
            unsafe {
                ptr::copy_nonoverlapping(self.original_bytes.as_ptr(), self.target, self.stolen_len);
                let mut tmp: DWORD = 0;
                VirtualProtect(self.target as *mut c_void, self.stolen_len, old_prot, &mut tmp);
                FlushInstructionCache(
                    GetCurrentProcess(),
                    self.target as *const c_void,
                    self.stolen_len,
                );
                freeze.relocate_rip(
                    self.trampoline as usize,
                    self.stolen_len,
                    self.target as usize,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_ORIG: AtomicUsize = AtomicUsize::new(0);

    type FnAdd = unsafe extern "C" fn(i32, i32) -> i32;

    unsafe extern "C" fn test_detour(a: i32, b: i32) -> i32 {
        let orig: FnAdd = unsafe { core::mem::transmute(TEST_ORIG.load(Ordering::Acquire)) };
        unsafe { orig(a, b) + 100 }
    }

    #[test]
    fn context64_abi_layout() {
        assert_eq!(core::mem::size_of::<CONTEXT64>(), 1232);
        assert_eq!(core::mem::align_of::<CONTEXT64>(), 16);
        assert_eq!(core::mem::offset_of!(CONTEXT64, context_flags), 0x30);
        assert_eq!(core::mem::offset_of!(CONTEXT64, rip), 0xF8);
    }

    #[test]
    fn inline_hook_install_call_and_restore() {
        // Synthesize a 24-byte Win64 function with a 15-byte NOP-padded prologue:
        //   15 x NOP (0x90)
        //   8D 04 11 -> lea eax, [rcx + rdx]
        //   C3       -> ret
        let code_page = unsafe {
            VirtualAlloc(
                ptr::null_mut(),
                64,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8
        };
        assert!(!code_page.is_null());

        let mut stub = [0x90u8; 20];
        stub[15] = 0x8D;
        stub[16] = 0x04;
        stub[17] = 0x11;
        stub[18] = 0xC3;

        unsafe {
            ptr::copy_nonoverlapping(stub.as_ptr(), code_page, stub.len());
            FlushInstructionCache(GetCurrentProcess(), code_page as *const c_void, stub.len());

            let func: FnAdd = core::mem::transmute(code_page);
            assert_eq!(func(7, 5), 12);

            let hook = InlineHook::install(
                code_page,
                test_detour as *const () as usize,
                15,
                &TEST_ORIG,
            )
            .expect("InlineHook::install should succeed");

            assert_eq!(func(7, 5), 112);

            hook.restore();
            assert_eq!(func(7, 5), 12);

            VirtualFree(hook.trampoline as *mut c_void, 0, MEM_RELEASE);
            VirtualFree(code_page as *mut c_void, 0, MEM_RELEASE);
        }
    }
}
