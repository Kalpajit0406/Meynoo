#![cfg(windows)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12CreateDevice, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC,
    ID3D12CommandQueue, ID3D12Device,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2,
    IDXGISwapChain3,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
};
use windows_core::{Interface, PCWSTR, w};
use windows_sys::Win32::System::LibraryLoader::{
    DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW, LoadLibraryW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F4};

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[test]
fn release_dll_attaches_to_cached_title_image_and_hooks_d3d12_present() {
    // Ensure user32.dll!GetAsyncKeyState is in this executable's IAT so the IAT hook is exercised.
    let _ = unsafe { GetAsyncKeyState(i32::from(VK_F4)) };
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dll_path = manifest_dir
        .join("target")
        .join("release")
        .join("victory_mod_menu.dll");
    assert!(
        dll_path.exists(),
        "build release DLL first: {}",
        dll_path.display()
    );

    let log_path = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("victory").join("logs").join("mod-menu.log"))
        .unwrap_or_else(|| PathBuf::from("mod-menu.log"));
    let _ = std::fs::remove_file(&log_path);

    // Force victory_mod_menu.dll to load into this process via LoadLibraryW.
    let dll_w = to_wide(&dll_path.to_string_lossy());
    // SAFETY: valid path to our release DLL.
    let hmod = unsafe { LoadLibraryW(dll_w.as_ptr()) };
    assert!(!hmod.is_null(), "LoadLibraryW(victory_mod_menu.dll) failed");

    // Wait for hooks::init() to finish installing DXGI/D3D12 + IAT hooks.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut log_text = String::new();
    while Instant::now() < deadline {
        if let Ok(t) = std::fs::read_to_string(&log_path) {
            log_text = t;
            if log_text.contains("DXGI / D3D12 overlay hooks installed") {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        log_text.contains("DXGI / D3D12 overlay hooks installed"),
        "DXGI hooks did not install in time; log:\n{log_text}"
    );
    assert!(
        log_text.contains("hooked user32.dll!GetAsyncKeyState IAT"),
        "GetAsyncKeyState IAT hook missing; log:\n{log_text}"
    );

    // Map the real cached GTA VI PE image (without executing it) and verify LoadLibraryExW hook attaches cleanly.
    let title_img = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| {
            p.join("victory")
                .join("cache")
                .join("images")
                .join("victory-image-b99f876b74d4a77f.dll")
        });
    if let Some(title_img) = title_img
        && title_img.exists()
    {
        let title_w = to_wide(&title_img.to_string_lossy());
        // SAFETY: mapping PE sections read-only/copy-on-write without running DllMain.
        let title_mod = unsafe {
            LoadLibraryExW(
                title_w.as_ptr(),
                std::ptr::null_mut(),
                DONT_RESOLVE_DLL_REFERENCES,
            )
        };
        assert!(
            !title_mod.is_null(),
            "LoadLibraryExW failed for {}",
            title_img.display()
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(t) = std::fs::read_to_string(&log_path) {
                log_text = t;
                if log_text.contains("mod menu:") {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            log_text.contains("places, natives "),
            "Expected the mod-menu start summary on the real GTA VI image; log:\n{log_text}"
        );
    }

    // Exercise real D3D12 + DXGI swapchain Present and ResizeBuffers through the installed vtable hooks.
    unsafe {
        let hwnd = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            PCWSTR(w!("mod-menu-smoke").as_ptr()),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            640,
            480,
            None,
            None,
            None,
            None,
        )
        .expect("CreateWindowExW");

        let mut dev: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut dev).expect("D3D12CreateDevice");
        let dev = dev.unwrap();

        let q_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        let queue: ID3D12CommandQueue = dev
            .CreateCommandQueue(&q_desc)
            .expect("CreateCommandQueue");

        let factory: IDXGIFactory2 =
            CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("CreateDXGIFactory2");
        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 640,
            Height: 480,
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
        let sc: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(&queue, hwnd, &sc_desc, None, None)
            .expect("CreateSwapChainForHwnd")
            .cast()
            .expect("cast IDXGISwapChain3");

        for _ in 0..5 {
            sc.Present(0, Default::default()).ok().expect("Present");
        }
        sc.ResizeBuffers(2, 800, 600, DXGI_FORMAT_R8G8B8A8_UNORM, Default::default())
            .expect("ResizeBuffers");
        for _ in 0..3 {
            sc.Present(0, Default::default()).ok().expect("Present after resize");
        }

        let _ = DestroyWindow(hwnd);
        let _ = std::ptr::null::<c_void>();
    }
}
