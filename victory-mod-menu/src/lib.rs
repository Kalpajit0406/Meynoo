//! Standalone GTA VI (1.0.2.1) F4 mod menu DLL for `VIctory-NVIDIA` (`victory\mods`).
//!
//! Licensed under GPL-3.0-or-later.

#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(any(windows, test))]
pub mod actions;
#[cfg(any(windows, test))]
pub mod config;
#[cfg(windows)]
mod callhook;
#[cfg(windows)]
mod hooks;
#[cfg(windows)]
mod overlay;

#[cfg(windows)]
unsafe extern "system" fn init_thread(_param: *mut core::ffi::c_void) -> u32 {
    hooks::init();
    0
}

/// DLL entry point invoked by the Windows loader.
///
/// # Safety
/// `hinst_dll` must be the valid module handle provided by the Windows loader.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    hinst_dll: *mut core::ffi::c_void,
    fdw_reason: u32,
    _lpv_reserved: *mut core::ffi::c_void,
) -> i32 {
    const DLL_PROCESS_ATTACH: u32 = 1;
    if fdw_reason == DLL_PROCESS_ATTACH {
        // SAFETY: standard DllMain initialization; spawn work off the loader lock.
        unsafe {
            windows_sys::Win32::System::LibraryLoader::DisableThreadLibraryCalls(hinst_dll);
            if let Ok(thread) = windows::Win32::System::Threading::CreateThread(
                None,
                0,
                Some(init_thread),
                None,
                Default::default(),
                None,
            ) {
                let _ = windows::Win32::Foundation::CloseHandle(thread);
            }
        }
    }
    1
}
