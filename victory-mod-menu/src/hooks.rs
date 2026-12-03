//! Process hooks for running the F4 mod menu as a standalone DLL inside `victory.exe`.
//!
//! 1. Title attachment: hooks `LoadLibraryExW`/`LoadLibraryW` in `victory.exe`'s IAT
//!    and scans already-loaded modules so `actions::start` runs on the mapped
//!    `victory-image-*.dll` before title code executes.
//! 2. Keyboard suppression: hooks `user32!GetAsyncKeyState` in `victory.exe`'s IAT
//!    so the game sees no keyboard input while `MOD_MENU_OPEN` is true, while our
//!    key-polling thread calls the real `GetAsyncKeyState`.
//! 3. Presentation overlay: hooks `dxgi.dll` (`CreateSwapChain`,
//!    `CreateSwapChainForHwnd`, `Present`, `Present1`, `ResizeBuffers`) and
//!    `d3d12.dll` (`ExecuteCommandLists`) via COM vtable patching.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, ID3D12CommandQueue, ID3D12Device,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT_TEST, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory, IDXGIFactory2, IDXGISwapChain1,
    IDXGISwapChain3,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
};
use windows_core::{HRESULT, Interface, w};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleA, GetModuleHandleW, GetProcAddress, LoadLibraryA,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

use crate::actions;
use crate::overlay::{MOD_MENU_OPEN, start_key_watcher, with_overlay};

const MIN_TITLE_IMAGE_BYTES: usize = 16 * 1024 * 1024;

static TITLE_HOOK_LOCK: Mutex<()> = Mutex::new(());
static TITLE_DONE: AtomicBool = AtomicBool::new(false);

static REAL_LOAD_LIBRARY_EX_W: AtomicUsize = AtomicUsize::new(0);
static REAL_LOAD_LIBRARY_W: AtomicUsize = AtomicUsize::new(0);
static REAL_GET_ASYNC_KEY_STATE: AtomicUsize = AtomicUsize::new(0);

static ORIG_CREATE_SWAP_CHAIN: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_SWAP_CHAIN_FOR_HWND: AtomicUsize = AtomicUsize::new(0);
static ORIG_PRESENT: AtomicUsize = AtomicUsize::new(0);
static ORIG_PRESENT1: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESIZE_BUFFERS: AtomicUsize = AtomicUsize::new(0);
static ORIG_EXECUTE_COMMAND_LISTS: AtomicUsize = AtomicUsize::new(0);

static SWAP_CHAIN_QUEUES: LazyLock<Mutex<HashMap<usize, ID3D12CommandQueue>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static DEVICE_QUEUES: LazyLock<Mutex<HashMap<usize, ID3D12CommandQueue>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Where the menu log lives.
pub(crate) fn log_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("victory").join("logs").join("mod-menu.log"))
        .unwrap_or_else(|| PathBuf::from("mod-menu.log"))
}

/// UTC `HH:MM:SS` for a log line.
fn log_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!(
        "{:02}:{:02}:{:02}",
        (secs / 3600) % 24,
        (secs / 60) % 60,
        secs % 60
    )
}

pub(crate) fn log_line(msg: &str) {
    let stamp = log_stamp();
    eprintln!("[victory-mod-menu {stamp}] {msg}");
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Keep one rotation: a log past 1 MB is renamed, so a long session does
    // not grow without bound and the newest lines stay cheap to read.
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > 1_000_000) {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{stamp} {msg}");
    }
}

/// The last `lines` lines of the log, for the diagnostics page. Only the
/// last 4 KB is read: the page asks for this every frame.
pub(crate) fn log_tail(lines: usize) -> Vec<String> {
    let Ok(mut file) = std::fs::File::open(log_path()) else {
        return Vec::new();
    };
    let end = file.metadata().map_or(0, |meta| meta.len());
    if file
        .seek(SeekFrom::Start(end.saturating_sub(4096)))
        .is_err()
    {
        return Vec::new();
    }
    let mut text = String::new();
    if file.read_to_string(&mut text).is_err() {
        return Vec::new();
    }
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..]
        .iter()
        .map(|line| (*line).to_owned())
        .collect()
}

/// Reads `SizeOfImage` from a mapped PE module header, or `None` if invalid.
unsafe fn pe_image_size(base: usize) -> Option<usize> {
    if base == 0 || (base & 3) != 0 {
        return None;
    }
    // SAFETY: caller passes a loaded non-datafile module handle.
    unsafe {
        if *(base as *const u16) != 0x5A4D {
            return None;
        }
        let lfanew = *((base + 0x3C) as *const u32) as usize;
        if lfanew > 0x1000 || *((base + lfanew) as *const u32) != 0x0000_4550 {
            return None;
        }
        let opt = base + lfanew + 24;
        if *(opt as *const u16) != 0x20B {
            return None;
        }
        Some(*((opt + 56) as *const u32) as usize)
    }
}

fn try_attach_title(base: usize, size: usize, name: &str) {
    if TITLE_DONE.load(Ordering::Acquire) {
        return;
    }
    if !name.to_ascii_lowercase().contains("victory-image-") || size < MIN_TITLE_IMAGE_BYTES {
        return;
    }
    let _guard = TITLE_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if TITLE_DONE.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: `base..base+size` is the newly mapped title image before title threads run.
    let res = unsafe { actions::start(base, size) };
    TITLE_DONE.store(true, Ordering::Release);
    match res {
        Ok(said) => log_line(&format!("{said}; F4 opens it (module {name} @ {base:#x})")),
        Err(why) => log_line(&format!("mod menu: off: {why} (module {name} @ {base:#x})")),
    }
}

fn scan_loaded_modules() {
    if TITLE_DONE.load(Ordering::Acquire) {
        return;
    }
    let pid = std::process::id();
    // SAFETY: snapshot of modules in the current process.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return;
    }
    let mut me: MODULEENTRY32W = unsafe { std::mem::zeroed() };
    me.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
    // SAFETY: initialized `MODULEENTRY32W` buffer.
    let mut ok = unsafe { Module32FirstW(snap, &mut me) } != 0;
    while ok {
        let len = me
            .szModule
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(me.szModule.len());
        let name = String::from_utf16_lossy(&me.szModule[..len]);
        try_attach_title(me.modBaseAddr as usize, me.modBaseSize as usize, &name);
        if TITLE_DONE.load(Ordering::Acquire) {
            break;
        }
        // SAFETY: advancing the module snapshot.
        ok = unsafe { Module32NextW(snap, &mut me) } != 0;
    }
    // SAFETY: closing snapshot handle.
    unsafe { CloseHandle(snap) };
}

/// Patches one named import in the main executable's IAT, returning the previous address.
unsafe fn patch_exe_iat(dll_name: &str, func_name: &str, replacement: usize) -> Option<usize> {
    // SAFETY: main executable image stays mapped for the lifetime of the process.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    if base == 0 {
        return None;
    }
    // SAFETY: reading PE headers of the main executable.
    unsafe {
        if *(base as *const u16) != 0x5A4D {
            return None;
        }
        let lfanew = *((base + 0x3C) as *const u32) as usize;
        if *((base + lfanew) as *const u32) != 0x0000_4550 {
            return None;
        }
        let opt = base + lfanew + 24;
        if *(opt as *const u16) != 0x20B {
            return None;
        }
        let import_rva = *((opt + 112 + 8) as *const u32) as usize;
        if import_rva == 0 {
            return None;
        }
        let mut desc = base + import_rva;
        loop {
            let orig_first_thunk = *(desc as *const u32) as usize;
            let name_rva = *((desc + 12) as *const u32) as usize;
            let first_thunk = *((desc + 16) as *const u32) as usize;
            if name_rva == 0 && first_thunk == 0 {
                break;
            }
            if name_rva != 0 && first_thunk != 0 {
                let imp_dll = CStr::from_ptr((base + name_rva) as *const i8)
                    .to_string_lossy();
                if imp_dll.eq_ignore_ascii_case(dll_name) {
                    let ilt_base = base + if orig_first_thunk != 0 { orig_first_thunk } else { first_thunk };
                    let iat_base = base + first_thunk;
                    let mut idx = 0usize;
                    loop {
                        let thunk = *((ilt_base + idx * 8) as *const u64);
                        if thunk == 0 {
                            break;
                        }
                        if (thunk & (1u64 << 63)) == 0 {
                            let hint_name = base + (thunk & 0x7FFF_FFFF) as usize;
                            let name = CStr::from_ptr((hint_name + 2) as *const i8)
                                .to_string_lossy();
                            if name == func_name {
                                let slot = (iat_base + idx * 8) as *mut usize;
                                let mut old_prot = 0u32;
                                if VirtualProtect(
                                    slot.cast::<c_void>(),
                                    std::mem::size_of::<usize>(),
                                    PAGE_READWRITE,
                                    &mut old_prot,
                                ) != 0
                                {
                                    let old = *slot;
                                    *slot = replacement;
                                    let mut unused = 0u32;
                                    let _ = VirtualProtect(
                                        slot.cast::<c_void>(),
                                        std::mem::size_of::<usize>(),
                                        old_prot,
                                        &mut unused,
                                    );
                                    return Some(old);
                                }
                            }
                        }
                        idx += 1;
                    }
                }
            }
            desc += 20;
        }
    }
    None
}

/// Patches a single COM vtable slot, storing the original entry in `orig_out` once.
unsafe fn patch_vtable_slot(
    vtbl: *const usize,
    index: usize,
    hook_fn: usize,
    orig_out: &AtomicUsize,
) -> bool {
    if vtbl.is_null() {
        return false;
    }
    // SAFETY: caller provides a live COM vtable pointer and valid slot index.
    unsafe {
        let slot = vtbl.add(index).cast_mut();
        let current = *slot;
        if current == hook_fn {
            return true;
        }
        let mut old_prot = 0u32;
        if VirtualProtect(
            slot.cast::<c_void>(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old_prot,
        ) == 0
        {
            return false;
        }
        let _ = orig_out.compare_exchange(0, current, Ordering::AcqRel, Ordering::Acquire);
        *slot = hook_fn;
        let mut unused = 0u32;
        let _ = VirtualProtect(
            slot.cast::<c_void>(),
            std::mem::size_of::<usize>(),
            old_prot,
            &mut unused,
        );
        true
    }
}

fn wide_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: NUL-terminated UTF-16 path passed to LoadLibrary*.
    unsafe {
        while *ptr.add(len) != 0 && len < 4096 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

unsafe extern "system" fn hook_load_library_ex_w(
    lib_file_name: *const u16,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    let orig: unsafe extern "system" fn(*const u16, *mut c_void, u32) -> *mut c_void =
        unsafe { std::mem::transmute(REAL_LOAD_LIBRARY_EX_W.load(Ordering::Acquire)) };
    let hmod = unsafe { orig(lib_file_name, file, flags) };
    if !hmod.is_null() && (flags & 0x22) == 0 {
        let name = wide_to_string(lib_file_name);
        if name.to_ascii_lowercase().contains("victory-image-")
            && let Some(size) = unsafe { pe_image_size(hmod as usize) }
        {
            try_attach_title(hmod as usize, size, &name);
        }
    }
    hmod
}

unsafe extern "system" fn hook_load_library_w(lib_file_name: *const u16) -> *mut c_void {
    let orig: unsafe extern "system" fn(*const u16) -> *mut c_void =
        unsafe { std::mem::transmute(REAL_LOAD_LIBRARY_W.load(Ordering::Acquire)) };
    let hmod = unsafe { orig(lib_file_name) };
    if !hmod.is_null() {
        let name = wide_to_string(lib_file_name);
        if name.to_ascii_lowercase().contains("victory-image-")
            && let Some(size) = unsafe { pe_image_size(hmod as usize) }
        {
            try_attach_title(hmod as usize, size, &name);
        }
    }
    hmod
}

unsafe extern "system" fn hook_get_async_key_state(vkey: i32) -> i16 {
    if MOD_MENU_OPEN.load(Ordering::Relaxed) {
        return 0;
    }
    let orig: unsafe extern "system" fn(i32) -> i16 =
        unsafe { std::mem::transmute(REAL_GET_ASYNC_KEY_STATE.load(Ordering::Acquire)) };
    unsafe { orig(vkey) }
}

fn record_swap_chain_queue(sc: *mut c_void, queue_raw: *mut c_void) {
    if sc.is_null() || queue_raw.is_null() {
        return;
    }
    // SAFETY: `queue_raw` is an `IUnknown*` passed to `CreateSwapChain*`.
    let Some(unk) = (unsafe { windows_core::IUnknown::from_raw_borrowed(&queue_raw) }) else {
        return;
    };
    if let Ok(queue) = unk.cast::<ID3D12CommandQueue>() {
        SWAP_CHAIN_QUEUES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(sc as usize, queue);
    }
}

fn queue_for_swap_chain(sc: *mut c_void, back: &ID3D12Resource) -> Option<ID3D12CommandQueue> {
    if let Some(q) = SWAP_CHAIN_QUEUES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(sc as usize))
        .cloned()
    {
        return Some(q);
    }
    let mut dev: Option<ID3D12Device> = None;
    // SAFETY: `back` is a live swap-chain resource.
    unsafe { back.GetDevice(&mut dev).ok()? };
    let dev_raw = dev?.as_raw() as usize;
    DEVICE_QUEUES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&dev_raw)
        .cloned()
}

fn draw_on_swap_chain(sc_raw: *mut c_void) {
    thread_local! {
        static IN_PRESENT: Cell<bool> = const { Cell::new(false) };
    }
    let already = IN_PRESENT.with(|f| f.replace(true));
    if already {
        return;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            IN_PRESENT.with(|f| f.set(false));
        }
    }
    let _guard = Guard;

    // SAFETY: `sc_raw` is the live `IDXGISwapChain*` passed to `Present` / `Present1`.
    let Some(sc_unk) = (unsafe { windows_core::IUnknown::from_raw_borrowed(&sc_raw) }) else {
        return;
    };
    let Ok(sc3) = sc_unk.cast::<IDXGISwapChain3>() else {
        return;
    };
    let Ok(desc) = (unsafe { sc3.GetDesc1() }) else {
        return;
    };
    let idx = unsafe { sc3.GetCurrentBackBufferIndex() };
    let Ok(back) = (unsafe { sc3.GetBuffer::<ID3D12Resource>(idx) }) else {
        return;
    };
    let Some(queue) = queue_for_swap_chain(sc_raw, &back) else {
        return;
    };

    with_overlay(|ov| {
        ov.on_present(&queue, &back, (desc.Width, desc.Height), desc.Format);
    });
}

unsafe extern "system" fn hook_create_swap_chain(
    this: *mut c_void,
    device: *mut c_void,
    desc: *const c_void,
    swap_chain: *mut *mut c_void,
) -> HRESULT {
    let orig: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut *mut c_void,
    ) -> HRESULT = unsafe { std::mem::transmute(ORIG_CREATE_SWAP_CHAIN.load(Ordering::Acquire)) };
    let hr = unsafe { orig(this, device, desc, swap_chain) };
    if hr.is_ok() && !swap_chain.is_null() {
        // SAFETY: `swap_chain` succeeded.
        let sc = unsafe { *swap_chain };
        record_swap_chain_queue(sc, device);
    }
    hr
}

unsafe extern "system" fn hook_create_swap_chain_for_hwnd(
    this: *mut c_void,
    device: *mut c_void,
    hwnd: *mut c_void,
    desc: *const c_void,
    fs_desc: *const c_void,
    restrict: *mut c_void,
    swap_chain: *mut *mut c_void,
) -> HRESULT {
    let orig: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *const c_void,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT = unsafe {
        std::mem::transmute(ORIG_CREATE_SWAP_CHAIN_FOR_HWND.load(Ordering::Acquire))
    };
    let hr = unsafe { orig(this, device, hwnd, desc, fs_desc, restrict, swap_chain) };
    if hr.is_ok() && !swap_chain.is_null() {
        // SAFETY: `swap_chain` succeeded.
        let sc = unsafe { *swap_chain };
        record_swap_chain_queue(sc, device);
    }
    hr
}

unsafe extern "system" fn hook_present(
    this: *mut c_void,
    sync_interval: u32,
    flags: u32,
) -> HRESULT {
    if (flags & DXGI_PRESENT_TEST.0) == 0 {
        draw_on_swap_chain(this);
    }
    let orig: unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT =
        unsafe { std::mem::transmute(ORIG_PRESENT.load(Ordering::Acquire)) };
    unsafe { orig(this, sync_interval, flags) }
}

unsafe extern "system" fn hook_present1(
    this: *mut c_void,
    sync_interval: u32,
    present_flags: u32,
    present_params: *const c_void,
) -> HRESULT {
    if (present_flags & DXGI_PRESENT_TEST.0) == 0 {
        draw_on_swap_chain(this);
    }
    let orig: unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void) -> HRESULT =
        unsafe { std::mem::transmute(ORIG_PRESENT1.load(Ordering::Acquire)) };
    unsafe { orig(this, sync_interval, present_flags, present_params) }
}

unsafe extern "system" fn hook_resize_buffers(
    this: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: u32,
    swap_chain_flags: u32,
) -> HRESULT {
    with_overlay(|ov| ov.on_resize());
    let orig: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> HRESULT =
        unsafe { std::mem::transmute(ORIG_RESIZE_BUFFERS.load(Ordering::Acquire)) };
    unsafe { orig(this, buffer_count, width, height, new_format, swap_chain_flags) }
}

unsafe extern "system" fn hook_execute_command_lists(
    this: *mut c_void,
    num_command_lists: u32,
    command_lists: *const *mut c_void,
) {
    if !this.is_null() {
        // SAFETY: `this` is a live `ID3D12CommandQueue*`.
        if let Some(q) = unsafe { ID3D12CommandQueue::from_raw_borrowed(&this) } {
            let desc = unsafe { q.GetDesc() };
            if desc.Type == D3D12_COMMAND_LIST_TYPE_DIRECT {
                let mut dev: Option<ID3D12Device> = None;
                if unsafe { q.GetDevice(&mut dev) }.is_ok()
                    && let Some(dev) = dev
                {
                    let dev_raw = dev.as_raw() as usize;
                    let mut map = DEVICE_QUEUES.lock().unwrap_or_else(|e| e.into_inner());
                    map.entry(dev_raw).or_insert_with(|| q.clone());
                }
            }
        }
    }
    let orig: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) =
        unsafe { std::mem::transmute(ORIG_EXECUTE_COMMAND_LISTS.load(Ordering::Acquire)) };
    unsafe { orig(this, num_command_lists, command_lists) }
}

fn install_dxgi_hooks() -> Result<(), String> {
    type D3D12CreateDeviceFn = unsafe extern "system" fn(
        *mut c_void,
        u32,
        *const windows_core::GUID,
        *mut *mut c_void,
    ) -> HRESULT;
    type CreateDXGIFactory2Fn = unsafe extern "system" fn(
        u32,
        *const windows_core::GUID,
        *mut *mut c_void,
    ) -> HRESULT;

    // SAFETY: loading standard system D3D12 and DXGI libraries.
    let d3d12 = unsafe { LoadLibraryA(c"d3d12.dll".as_ptr().cast()) };
    if d3d12.is_null() {
        return Err("LoadLibraryA(d3d12.dll) failed".to_owned());
    }
    // SAFETY: loading standard system DXGI library.
    let dxgi = unsafe { LoadLibraryA(c"dxgi.dll".as_ptr().cast()) };
    if dxgi.is_null() {
        return Err("LoadLibraryA(dxgi.dll) failed".to_owned());
    }

    // SAFETY: resolving documented exports on d3d12.dll / dxgi.dll.
    let d3d12_create_device: D3D12CreateDeviceFn = unsafe {
        let p = GetProcAddress(d3d12, c"D3D12CreateDevice".as_ptr().cast())
            .ok_or("D3D12CreateDevice missing")?;
        std::mem::transmute(p)
    };
    // SAFETY: resolving documented export on dxgi.dll.
    let create_dxgi_factory2: CreateDXGIFactory2Fn = unsafe {
        let p = GetProcAddress(dxgi, c"CreateDXGIFactory2".as_ptr().cast())
            .ok_or("CreateDXGIFactory2 missing")?;
        std::mem::transmute(p)
    };

    // SAFETY: creating a temporary hidden window using built-in "STATIC" class.
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("victory-mod-menu-dummy"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            64,
            64,
            None,
            None,
            None,
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

    struct HwndGuard(HWND);
    impl Drop for HwndGuard {
        fn drop(&mut self) {
            // SAFETY: owned dummy window created above.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    let _hwnd_guard = HwndGuard(hwnd);

    let mut dev_raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: creating temporary D3D12 device on default adapter.
    let hr = unsafe {
        d3d12_create_device(
            std::ptr::null_mut(),
            D3D_FEATURE_LEVEL_11_0.0 as u32,
            &ID3D12Device::IID,
            &mut dev_raw,
        )
    };
    if hr.is_err() || dev_raw.is_null() {
        return Err(format!("dummy D3D12CreateDevice failed: {hr:?}"));
    }
    // SAFETY: `dev_raw` has refcount 1 from D3D12CreateDevice.
    let device = unsafe { ID3D12Device::from_raw(dev_raw) };

    let queue_desc = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
        ..Default::default()
    };
    // SAFETY: creating temporary direct command queue.
    let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&queue_desc) }
        .map_err(|e| format!("dummy CreateCommandQueue failed: {e}"))?;

    let mut fac_raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: creating DXGI factory directly from system dxgi.dll.
    let hr = unsafe { create_dxgi_factory2(0, &IDXGIFactory2::IID, &mut fac_raw) };
    if hr.is_err() || fac_raw.is_null() {
        return Err(format!("dummy CreateDXGIFactory2 failed: {hr:?}"));
    }
    // SAFETY: `fac_raw` has refcount 1 from CreateDXGIFactory2.
    let factory2 = unsafe { IDXGIFactory2::from_raw(fac_raw) };
    let factory: IDXGIFactory = factory2
        .cast()
        .map_err(|e| format!("cast IDXGIFactory failed: {e}"))?;

    let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: 64,
        Height: 64,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        ..Default::default()
    };
    // SAFETY: creating temporary swap chain to read DXGI vtable pointers.
    let swap_chain: IDXGISwapChain1 = unsafe {
        factory2.CreateSwapChainForHwnd(&queue, hwnd, &sc_desc, None, None)
    }
    .map_err(|e| format!("dummy CreateSwapChainForHwnd failed: {e}"))?;

    // SAFETY: reading primary COM vtable pointers from live objects.
    unsafe {
        let factory_vtbl = *(factory.as_raw() as *const *const usize);
        let factory2_vtbl = *(factory2.as_raw() as *const *const usize);
        let queue_vtbl = *(queue.as_raw() as *const *const usize);
        let sc_vtbl = *(swap_chain.as_raw() as *const *const usize);

        patch_vtable_slot(
            factory_vtbl,
            10,
            hook_create_swap_chain as *const () as usize,
            &ORIG_CREATE_SWAP_CHAIN,
        );
        patch_vtable_slot(
            factory2_vtbl,
            15,
            hook_create_swap_chain_for_hwnd as *const () as usize,
            &ORIG_CREATE_SWAP_CHAIN_FOR_HWND,
        );
        patch_vtable_slot(
            queue_vtbl,
            10,
            hook_execute_command_lists as *const () as usize,
            &ORIG_EXECUTE_COMMAND_LISTS,
        );
        patch_vtable_slot(
            sc_vtbl,
            8,
            hook_present as *const () as usize,
            &ORIG_PRESENT,
        );
        patch_vtable_slot(
            sc_vtbl,
            13,
            hook_resize_buffers as *const () as usize,
            &ORIG_RESIZE_BUFFERS,
        );
        patch_vtable_slot(
            sc_vtbl,
            22,
            hook_present1 as *const () as usize,
            &ORIG_PRESENT1,
        );
    }

    Ok(())
}

fn install_iat_hooks() {
    // 1. Key watcher + GetAsyncKeyState IAT hook on victory.exe
    // SAFETY: `user32.dll` is already loaded or loads cleanly.
    let user32 = unsafe {
        let h = GetModuleHandleA(c"user32.dll".as_ptr().cast());
        if h.is_null() {
            LoadLibraryA(c"user32.dll".as_ptr().cast())
        } else {
            h
        }
    };
    if !user32.is_null() {
        // SAFETY: resolving real user32!GetAsyncKeyState.
        if let Some(proc) = unsafe { GetProcAddress(user32, c"GetAsyncKeyState".as_ptr().cast()) } {
            let real_addr = proc as usize;
            REAL_GET_ASYNC_KEY_STATE.store(real_addr, Ordering::Release);
            // SAFETY: valid function pointer for `GetAsyncKeyState`.
            let real_fn: unsafe extern "system" fn(i32) -> i16 =
                unsafe { std::mem::transmute(real_addr) };
            start_key_watcher(real_fn);
            // SAFETY: patching victory.exe IAT.
            if let Some(old) = unsafe {
                patch_exe_iat(
                    "user32.dll",
                    "GetAsyncKeyState",
                    hook_get_async_key_state as *const () as usize,
                )
            } {
                REAL_GET_ASYNC_KEY_STATE.store(old, Ordering::Release);
                log_line("hooked user32.dll!GetAsyncKeyState IAT for menu input isolation");
            }
        }
    }

    // 2. LoadLibraryExW / LoadLibraryW IAT hooks so we catch victory-image-*.dll before spawn_main.
    // SAFETY: patching victory.exe IAT.
    if let Some(old) = unsafe {
        patch_exe_iat(
            "kernel32.dll",
            "LoadLibraryExW",
            hook_load_library_ex_w as *const () as usize,
        )
    } {
        REAL_LOAD_LIBRARY_EX_W.store(old, Ordering::Release);
        log_line("hooked kernel32.dll!LoadLibraryExW IAT");
    }
    // SAFETY: patching victory.exe IAT.
    if let Some(old) = unsafe {
        patch_exe_iat(
            "kernel32.dll",
            "LoadLibraryW",
            hook_load_library_w as *const () as usize,
        )
    } {
        REAL_LOAD_LIBRARY_W.store(old, Ordering::Release);
    }
}

/// Entry point run on a worker thread spawned from `DllMain`.
pub(crate) fn init() {
    if !actions::enabled() {
        log_line("disabled via VICTORY_MOD_MENU=0");
        return;
    }

    log_line("initializing standalone mod menu DLL");
    install_iat_hooks();
    scan_loaded_modules();

    match install_dxgi_hooks() {
        Ok(()) => log_line("DXGI / D3D12 overlay hooks installed; F4 opens menu"),
        Err(why) => log_line(&format!("DXGI / D3D12 hook failed: {why}")),
    }

    // Fallback poll in case `victory-image-*.dll` is mapped via a path other than the IAT hook.
    while !TITLE_DONE.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(25));
        scan_loaded_modules();
    }
}
