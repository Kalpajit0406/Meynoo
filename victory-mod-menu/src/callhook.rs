//! Windows x86-64 call-site redirection and return-address interception.
//!
//! Used by [`crate::mod_menu_actions`] to hook a single `call rel32` site in
//! the mapped title image, inspect/replace its return address before the
//! target runs, and run a callback when the target returns.

use std::ffi::c_void;
use std::ptr::{copy_nonoverlapping, null, null_mut};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Saved volatile registers and the stack's return address at entry to a
/// redirected `call` site.
#[repr(C)]
pub struct Regs {
    pub rax: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub ret: u64,
}

const PAGE_SIZE: usize = 4096;
const ALLOC_GRANULARITY: usize = 0x10000;
const NEAR_RADIUS: usize = 0x7000_0000;

/// Allocates a `PAGE_READWRITE` page within `rel32` reach of `anchor`.
fn alloc_near(anchor: usize, size: usize) -> Result<*mut u8, String> {
    let min_addr = anchor.saturating_sub(NEAR_RADIUS);
    let max_addr = anchor.saturating_add(NEAR_RADIUS);
    let mut cursor = min_addr;
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    while cursor < max_addr {
        // SAFETY: `mbi` is valid for writes.
        let queried = unsafe {
            VirtualQuery(
                cursor as *const c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 {
            break;
        }
        let region_start = mbi.BaseAddress as usize;
        let region_end = region_start.saturating_add(mbi.RegionSize);
        if mbi.State == MEM_FREE {
            let aligned = region_start.next_multiple_of(ALLOC_GRANULARITY);
            if aligned >= min_addr && aligned.saturating_add(size) <= region_end.min(max_addr) {
                // SAFETY: reserving/committing a free region returned by VirtualQuery.
                let mem = unsafe {
                    VirtualAlloc(
                        aligned as *const c_void,
                        size,
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_READWRITE,
                    )
                };
                if !mem.is_null() {
                    return Ok(mem.cast::<u8>());
                }
            }
        }
        if region_end <= cursor {
            break;
        }
        cursor = region_end;
    }
    Err("no free executable memory within rel32 reach".to_owned())
}

/// Seals `ptr..ptr+size` as `PAGE_EXECUTE_READ` and flushes the instruction cache.
unsafe fn seal_rx(ptr: *mut u8, size: usize) -> Result<(), String> {
    let mut old = 0u32;
    // SAFETY: `ptr..ptr+size` was just allocated by VirtualAlloc.
    let ok = unsafe { VirtualProtect(ptr.cast::<c_void>(), size, PAGE_EXECUTE_READ, &mut old) };
    if ok == 0 {
        return Err(format!(
            "VirtualProtect(RX) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: valid address range in the current process.
    unsafe { FlushInstructionCache(GetCurrentProcess(), ptr.cast::<c_void>(), size) };
    Ok(())
}

/// Builds a return-interception stub that invokes `after(rax, slot)` after the
/// hooked function returns, then returns to `*slot`.
pub fn after_stub(after: unsafe extern "C" fn(u64, *mut u64)) -> Result<usize, String> {
    // SAFETY: plain VirtualAlloc of one private RW page.
    let page = unsafe { VirtualAlloc(null(), PAGE_SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
        .cast::<u8>();
    if page.is_null() {
        return Err(format!(
            "VirtualAlloc for after_stub failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    // At entry (`ret` already popped by the hooked callee): rsp % 16 == 0.
    // push 0                        ; slot at [rsp]           (rsp % 16 == 8)
    // push rax                      ; save return rax         (rsp % 16 == 0)
    // sub  rsp, 0x30                ; 0x20 shadow + 0x10 xmm0 (rsp % 16 == 0)
    // movdqu [rsp + 0x20], xmm0
    // mov  rcx, rax                 ; arg1: rax
    // lea  rdx, [rsp + 0x38]        ; arg2: &mut slot
    // mov  rax, <after>
    // call rax
    // movdqu xmm0, [rsp + 0x20]
    // add  rsp, 0x30
    // pop  rax
    // ret                           ; pops *slot
    let mut code = Vec::with_capacity(64);
    code.extend_from_slice(&[0x6A, 0x00]); // push 0
    code.push(0x50); // push rax
    code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x30]); // sub rsp, 0x30
    code.extend_from_slice(&[0xF3, 0x0F, 0x7F, 0x44, 0x24, 0x20]); // movdqu [rsp+0x20], xmm0
    code.extend_from_slice(&[0x48, 0x89, 0xC1]); // mov rcx, rax
    code.extend_from_slice(&[0x48, 0x8D, 0x54, 0x24, 0x38]); // lea rdx, [rsp+0x38]
    code.extend_from_slice(&[0x48, 0xB8]); // mov rax, imm64
    code.extend_from_slice(&(after as usize as u64).to_le_bytes());
    code.extend_from_slice(&[0xFF, 0xD0]); // call rax
    code.extend_from_slice(&[0xF3, 0x0F, 0x6F, 0x44, 0x24, 0x20]); // movdqu xmm0, [rsp+0x20]
    code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x30]); // add rsp, 0x30
    code.push(0x58); // pop rax
    code.push(0xC3); // ret

    // SAFETY: `code.len() <= PAGE_SIZE` and `page` is writable.
    unsafe {
        std::ptr::write_bytes(page, 0xCC, PAGE_SIZE);
        copy_nonoverlapping(code.as_ptr(), page, code.len());
        seal_rx(page, PAGE_SIZE)?;
    }
    Ok(page as usize)
}

/// Redirects the 5-byte `call rel32` instruction at `call_site` (which must
/// currently target `expected_target`) through a thunk that calls
/// `before(&mut Regs)` and then tail-jumps to `expected_target`.
///
/// # Safety
/// `call_site` must point to a valid 5-byte `E8 rel32` instruction in mapped
/// executable memory, and no thread may be executing at `call_site` while it
/// is patched.
pub unsafe fn redirect_call(
    call_site: usize,
    expected_target: usize,
    before: unsafe extern "C" fn(*mut Regs),
) -> Result<(), String> {
    // SAFETY: caller guarantees `call_site..call_site+5` is readable.
    let insn = unsafe { std::slice::from_raw_parts(call_site as *const u8, 5) };
    if insn[0] != 0xE8 {
        return Err(format!("expected E8 call at {call_site:#x}, found {:#04x}", insn[0]));
    }
    let rel = i32::from_le_bytes([insn[1], insn[2], insn[3], insn[4]]);
    let next = call_site + 5;
    let actual_target = next.wrapping_add_signed(rel as isize);
    if actual_target != expected_target {
        return Err(format!(
            "call at {call_site:#x} targets {actual_target:#x}, expected {expected_target:#x}"
        ));
    }

    let thunk = alloc_near(next, PAGE_SIZE)?;

    // At entry (`call` pushed `ret`): rsp % 16 == 8.
    // Push volatile GP registers in reverse order of `Regs` -> 7 * 8 = 56 bytes,
    // leaving rsp % 16 == 0 and `rsp` pointing to `Regs`.
    let mut code = Vec::with_capacity(128);
    code.extend_from_slice(&[0x41, 0x53]); // push r11
    code.extend_from_slice(&[0x41, 0x52]); // push r10
    code.extend_from_slice(&[0x41, 0x51]); // push r9
    code.extend_from_slice(&[0x41, 0x50]); // push r8
    code.push(0x52); // push rdx
    code.push(0x51); // push rcx
    code.push(0x50); // push rax
    code.extend_from_slice(&[0x48, 0x89, 0xE1]); // mov rcx, rsp (&mut Regs)
    code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x60]); // sub rsp, 0x60 (shadow + xmm0..3)
    code.extend_from_slice(&[0xF3, 0x0F, 0x7F, 0x44, 0x24, 0x20]); // movdqu [rsp+0x20], xmm0
    code.extend_from_slice(&[0xF3, 0x0F, 0x7F, 0x4C, 0x24, 0x30]); // movdqu [rsp+0x30], xmm1
    code.extend_from_slice(&[0xF3, 0x0F, 0x7F, 0x54, 0x24, 0x40]); // movdqu [rsp+0x40], xmm2
    code.extend_from_slice(&[0xF3, 0x0F, 0x7F, 0x5C, 0x24, 0x50]); // movdqu [rsp+0x50], xmm3
    code.extend_from_slice(&[0x48, 0xB8]); // mov rax, imm64
    code.extend_from_slice(&(before as usize as u64).to_le_bytes());
    code.extend_from_slice(&[0xFF, 0xD0]); // call rax
    code.extend_from_slice(&[0xF3, 0x0F, 0x6F, 0x44, 0x24, 0x20]); // movdqu xmm0, [rsp+0x20]
    code.extend_from_slice(&[0xF3, 0x0F, 0x6F, 0x4C, 0x24, 0x30]); // movdqu xmm1, [rsp+0x30]
    code.extend_from_slice(&[0xF3, 0x0F, 0x6F, 0x54, 0x24, 0x40]); // movdqu xmm2, [rsp+0x40]
    code.extend_from_slice(&[0xF3, 0x0F, 0x6F, 0x5C, 0x24, 0x50]); // movdqu xmm3, [rsp+0x50]
    code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x60]); // add rsp, 0x60
    code.push(0x58); // pop rax
    code.push(0x59); // pop rcx
    code.push(0x5A); // pop rdx
    code.extend_from_slice(&[0x41, 0x58]); // pop r8
    code.extend_from_slice(&[0x41, 0x59]); // pop r9
    code.extend_from_slice(&[0x41, 0x5A]); // pop r10
    code.extend_from_slice(&[0x41, 0x5B]); // pop r11
    code.extend_from_slice(&[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]); // jmp qword ptr [rip+0]
    code.extend_from_slice(&(expected_target as u64).to_le_bytes());

    // SAFETY: `code.len() <= PAGE_SIZE` and `thunk` is writable.
    unsafe {
        std::ptr::write_bytes(thunk, 0xCC, PAGE_SIZE);
        copy_nonoverlapping(code.as_ptr(), thunk, code.len());
        seal_rx(thunk, PAGE_SIZE)?;
    }

    let delta = (thunk as isize) - (next as isize);
    let new_rel = i32::try_from(delta)
        .map_err(|_| format!("thunk {thunk:#p} is out of rel32 range from {next:#x}"))?;

    let mut old = 0u32;
    // SAFETY: caller guarantees `call_site..call_site+5` is mapped code.
    let ok = unsafe {
        VirtualProtect(
            call_site as *const c_void,
            5,
            PAGE_EXECUTE_READWRITE,
            &mut old,
        )
    };
    if ok == 0 {
        return Err(format!(
            "VirtualProtect(RWX) at {call_site:#x} failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `call_site+1..call_site+5` is now writable.
    unsafe {
        copy_nonoverlapping(new_rel.to_le_bytes().as_ptr(), (call_site + 1) as *mut u8, 4);
        let mut unused = 0u32;
        let _ = VirtualProtect(call_site as *const c_void, 5, old, &mut unused);
        FlushInstructionCache(GetCurrentProcess(), call_site as *const c_void, 5);
    }
    let _ = null_mut::<u8>();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        static TRACE: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
        static SAVED_RET: RefCell<u64> = const { RefCell::new(0) };
        static AFTER_PTR: RefCell<usize> = const { RefCell::new(0) };
    }

    #[inline(never)]
    extern "C" fn sample_target(x: u32) -> u32 {
        TRACE.with(|t| t.borrow_mut().push("target"));
        x * 3 + 1
    }

    unsafe extern "C" fn sample_before(regs: *mut Regs) {
        TRACE.with(|t| t.borrow_mut().push("before"));
        // SAFETY: `regs` is provided by `redirect_call`'s thunk.
        let regs = unsafe { &mut *regs };
        assert_eq!(regs.rcx, 7);
        SAVED_RET.with(|r| *r.borrow_mut() = regs.ret);
        let stub = AFTER_PTR.with(|p| *p.borrow());
        regs.ret = stub as u64;
    }

    unsafe extern "C" fn sample_after(rax: u64, slot: *mut u64) {
        TRACE.with(|t| t.borrow_mut().push("after"));
        assert_eq!(rax, 22);
        let real = SAVED_RET.with(|r| *r.borrow());
        // SAFETY: `slot` is provided by `after_stub`.
        unsafe { *slot = real };
    }

    #[test]
    fn redirect_call_and_after_stub_preserve_args_and_return() {
        TRACE.with(|t| t.borrow_mut().clear());
        let stub = after_stub(sample_after).expect("after_stub");
        AFTER_PTR.with(|p| *p.borrow_mut() = stub);

        let target_addr = sample_target as *const () as usize;
        let caller = alloc_near(target_addr, PAGE_SIZE).expect("alloc_near caller");
        let call_site = (caller as usize) + 16;
        let rel = i32::try_from((target_addr as isize) - ((call_site + 5) as isize))
            .expect("sample_target within rel32");

        // sub rsp, 0x28; mov ecx, 7; call sample_target; add rsp, 0x28; ret
        let mut code = Vec::new();
        code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x28]); // 4 bytes
        code.extend_from_slice(&[0xB9, 0x07, 0x00, 0x00, 0x00]); // 5 bytes
        while code.len() < 16 {
            code.push(0x90); // nop pad to offset 16
        }
        code.push(0xE8);
        code.extend_from_slice(&rel.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28]);
        code.push(0xC3);

        // SAFETY: `caller` is a fresh private page sized PAGE_SIZE.
        unsafe {
            copy_nonoverlapping(code.as_ptr(), caller, code.len());
            seal_rx(caller, PAGE_SIZE).expect("seal caller");
            redirect_call(call_site, target_addr, sample_before).expect("redirect_call");
            let func: extern "C" fn() -> u32 = std::mem::transmute(caller);
            assert_eq!(func(), 22);
        }

        TRACE.with(|t| assert_eq!(*t.borrow(), vec!["before", "target", "after"]));
    }
}
