//! The F4 mod menu overlay: a Leila-style panel drawn into the swap chain's
//! back buffer with real Windows text and a gradient header.
//!
//! The look follows tshadofr/Leila patch 0018: a 400 px panel at 1080 lines
//! (scaled with the picture), a rose-to-violet header with the name and the
//! page, a dark gradient body, the picked row on a rose glow with a rounded
//! bar, ON/OFF as rounded pills, sliders with `‹ value ›`, pages with a
//! chevron, and a footer with a rose-to-violet rule, a status dot and what
//! the last action said for four seconds.
//!
//! Text is Windows' own (Segoe UI, anti-aliased): white on black into a DIB
//! section, its grey taken as cover and blended onto a float canvas in the
//! menu's colours. The canvas is then written in the swap chain's format and
//! copied onto the back buffer with `CopyTextureRegion` — no shaders, no
//! pipeline states, as before.
//!
//! Keys: F4 opens and closes, Up/Down pick, Enter runs, Left/Right change a
//! slider, Backspace goes back a page, Esc closes. While it is open the
//! game's keyboard is suppressed (`hooks.rs` reads [`MOD_MENU_OPEN`]).

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, CloseHandle, HANDLE, SIZE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, GetTextExtentPoint32W, HDC, HFONT, OUT_DEFAULT_PRECIS, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows_core::{Interface, PCWSTR};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_1, VK_2, VK_3, VK_4, VK_5, VK_6, VK_7, VK_8, VK_9, VK_BACK, VK_DOWN, VK_ESCAPE, VK_F4,
    VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::actions::{self, Action, Hold, Slider};

/// True while the F4 mod menu is open (`hooks.rs` suppresses game keyboard input).
pub(crate) static MOD_MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// Live presentation rate in tenths of an FPS, updated once per second from `Present`.
pub(crate) static FPS_TENTHS: AtomicU32 = AtomicU32::new(0);

/// The panel's sizes at a 1080-line picture, in pixels; `scale` is
/// thousandths of that.
const WIDTH: u32 = 400;
const HEADER: u32 = 74;
const ROW: u32 = 36;
const ROWS: u32 = 10;
const FOOTER: u32 = 44;
const PAD: u32 = 18;
const UPLOADS: usize = 4;

/// How long what an action said stays in the footer.
const SAID_FOR: Duration = Duration::from_secs(4);

/// The menu's colours, as RGB.
const ROSE: [u8; 3] = [0xF0, 0x4A, 0x7E];
const VIOLET: [u8; 3] = [0x74, 0x4C, 0xF0];
const BODY_TOP: [u8; 3] = [0x18, 0x12, 0x22];
const BODY_LOW: [u8; 3] = [0x0E, 0x0B, 0x14];
const TEXT: [u8; 3] = [0xF4, 0xF0, 0xF8];
const DIM: [u8; 3] = [0x9C, 0x92, 0xAE];
const ON: [u8; 3] = [0x4E, 0xD8, 0x8C];
const OFF: [u8; 3] = [0x4A, 0x42, 0x58];

const fn size(scale: u32) -> (u32, u32) {
    (
        WIDTH * scale / 1000,
        (HEADER + 10 + ROWS * ROW + FOOTER) * scale / 1000,
    )
}

/// A colour as the swap chain's format holds it.
fn pixel(format: DXGI_FORMAT, rgb: [u8; 3]) -> Option<Vec<u8>> {
    Some(match format {
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => {
            vec![rgb[2], rgb[1], rgb[0], 0xFF]
        }
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => {
            vec![rgb[0], rgb[1], rgb[2], 0xFF]
        }
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let v = |c: u8| u32::from(c) * 1023 / 255;
            (v(rgb[0]) | (v(rgb[1]) << 10) | (v(rgb[2]) << 20) | (3 << 30))
                .to_le_bytes()
                .to_vec()
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            let mut out = Vec::with_capacity(8);
            for c in rgb {
                out.extend_from_slice(&half(f32::from(c) / 255.0).to_le_bytes());
            }
            out.extend_from_slice(&half(1.0).to_le_bytes());
            out
        }
        _ => return None,
    })
}

/// A `f32` as a half float.
fn half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let mant = bits & 0x7F_FFFF;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = (mant | 0x80_0000) >> (1 - exp);
        return sign | (m >> 13) as u16;
    }
    if exp >= 31 {
        return sign | 0x7C00;
    }
    sign | ((exp as u16) << 10) | (mant >> 13) as u16
}

fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer for the duration of the ResourceBarrier call.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// A canvas of RGB in [0, 1], `w` by `h`.
struct Canvas {
    w: u32,
    h: u32,
    px: Vec<[f32; 3]>,
}

fn rgb(c: [u8; 3]) -> [f32; 3] {
    c.map(|v| f32::from(v) / 255.0)
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

impl Canvas {
    fn blend(&mut self, x: i32, y: i32, c: [f32; 3], a: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || a <= 0.0 {
            return;
        }
        let p = &mut self.px[(y as u32 * self.w + x as u32) as usize];
        *p = mix(*p, c, a.min(1.0));
    }

    /// A rectangle with corners rounded by `r`, its edges smoothed.
    fn round_rect(&mut self, x0: f32, y0: f32, w: f32, h: f32, r: f32, c: [f32; 3], a: f32) {
        for y in y0.floor() as i32..(y0 + h).ceil() as i32 {
            for x in x0.floor() as i32..(x0 + w).ceil() as i32 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let dx = (x0 + r - px).max(px - (x0 + w - r)).max(0.0);
                let dy = (y0 + r - py).max(py - (y0 + h - r)).max(0.0);
                let d = (dx * dx + dy * dy).sqrt() - r;
                let inside = (0.5 - d).clamp(0.0, 1.0);
                let edge = (x0 - px + 0.5)
                    .max(px - (x0 + w) + 0.5)
                    .max(y0 - py + 0.5)
                    .max(py - (y0 + h) + 0.5);
                let cover = inside * (1.0 - edge.clamp(0.0, 1.0));
                self.blend(x, y, c, cover * a);
            }
        }
    }
}

/// Text drawn by Windows (anti-aliased, Segoe UI) into a DIB section and
/// blended onto a canvas in the colour given.
struct Pen {
    dc: HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    bits: *mut u8,
    w: u32,
    h: u32,
}

/// What a line of text is: where, how big and in what.
struct Words<'a> {
    text: &'a str,
    x: i32,
    y: i32,
    px: i32,
    bold: bool,
    colour: [f32; 3],
    alpha: f32,
    /// `x` is where it ends.
    right: bool,
}

impl Pen {
    fn new(w: u32, h: u32) -> Option<Pen> {
        if w == 0 || h == 0 {
            return None;
        }
        // SAFETY: a memory DC and a top-down 32-bit DIB section of that size, ours until dropped.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(dc);
                return None;
            };
            SelectObject(dc, bitmap.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            Some(Pen {
                dc,
                bitmap,
                bits: bits.cast(),
                w,
                h,
            })
        }
    }

    /// Writes `words` onto `canvas`; gives their width.
    fn write(&self, canvas: &mut Canvas, words: Words) -> i32 {
        let wide: Vec<u16> = words.text.encode_utf16().collect();
        let face: Vec<u16> = if words.bold {
            "Segoe UI Semibold"
        } else {
            "Segoe UI"
        }
        .encode_utf16()
        .chain(Some(0))
        .collect();
        // SAFETY: our DC and bitmap; the font is made, used and deleted here.
        unsafe {
            let font: HFONT = CreateFontW(
                -words.px,
                0,
                0,
                0,
                if words.bold { 600 } else { 400 },
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                PCWSTR(face.as_ptr()),
            );
            let old = SelectObject(self.dc, font.into());
            let mut extent = SIZE::default();
            let _ = GetTextExtentPoint32W(self.dc, &wide, &mut extent);
            let x = if words.right {
                words.x - extent.cx
            } else {
                words.x
            };
            std::ptr::write_bytes(self.bits, 0, (self.w * self.h * 4) as usize);
            let _ = TextOutW(self.dc, x, words.y, &wide);
            let _ = GdiFlush();
            let pixels = std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize);
            let y0 = (words.y.max(0) as u32).min(self.h);
            let y1 = ((words.y + words.px * 2).max(0) as u32).min(self.h);
            let x0 = (x.max(0) as u32).min(self.w);
            let x1 = ((x + extent.cx + 2).max(0) as u32).min(self.w);
            for py in y0..y1 {
                for qx in x0..x1 {
                    let i = ((py * self.w + qx) * 4) as usize;
                    let cover = f32::from(pixels[i + 1]) / 255.0;
                    canvas.blend(qx as i32, py as i32, words.colour, cover * words.alpha);
                }
            }
            SelectObject(self.dc, old);
            let _ = DeleteObject(font.into());
            extent.cx
        }
    }
}

impl Drop for Pen {
    fn drop(&mut self) {
        // SAFETY: ours, made in `new`.
        unsafe {
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
    used: bool,
}

// SAFETY: D3D12 resources are free-threaded; mapped pointers are only written under the overlay mutex.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(device: &ID3D12Device, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (width, height) = size(scale);
        let pitch = (width * pixel(format, TEXT)?.len() as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);

        let upload_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };

        let mut uploads = Vec::with_capacity(UPLOADS);
        for _ in 0..UPLOADS {
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: creating a plain upload buffer on a live device.
            unsafe {
                device
                    .CreateCommittedResource(
                        &upload_heap,
                        D3D12_HEAP_FLAG_NONE,
                        &buf_desc,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                        None,
                        &mut res,
                    )
                    .ok()?;
            }
            let res = res?;
            let mut ptr: *mut c_void = std::ptr::null_mut();
            // SAFETY: persistent map of an upload buffer.
            unsafe { res.Map(0, None, Some(&mut ptr)).ok()? }
            if ptr.is_null() {
                return None;
            }
            uploads.push((res, ptr.cast::<u8>()));
        }

        let default_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: creating a plain default-heap buffer on a live device.
        unsafe {
            device
                .CreateCommittedResource(
                    &default_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut card,
                )
                .ok()?;
        }

        Some(Buffers {
            format,
            scale,
            pitch,
            uploads,
            card: card?,
            turn: 0,
            fresh: false,
            used: false,
        })
    }

    fn write(&mut self, view: &View, slot: usize) {
        let Some(picture) = paint(view, self.format, self.scale, self.pitch as usize) else {
            return;
        };
        self.turn = slot % UPLOADS;
        // SAFETY: `uploads[self.turn]` corresponds to `allocators[slot]`, whose fence was waited on.
        unsafe {
            std::ptr::copy_nonoverlapping(
                picture.as_ptr(),
                self.uploads[self.turn].1,
                picture.len(),
            );
        }
        self.fresh = true;
    }
}

/// A page of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Home,
    Player,
    Abilities,
    Vehicle,
    VehicleLights,
    VehicleMore,
    Spawn,
    Weapons,
    Money,
    World,
    Environment,
    Teleport,
    Slots,
    SlotSave,
    Info,
    Settings,
    Tools,
    Diagnostics,
    Favorites,
    CheatTestA,
    CheatTestB,
    SlotNames,
}

impl Page {
    /// Every page: the tests walk it, and the menu stores the page to reopen
    /// on by its index.
    const ALL: [Page; 22] = [
        Page::Home,
        Page::Player,
        Page::Abilities,
        Page::Vehicle,
        Page::VehicleLights,
        Page::VehicleMore,
        Page::Spawn,
        Page::Weapons,
        Page::Money,
        Page::World,
        Page::Environment,
        Page::Teleport,
        Page::Slots,
        Page::SlotSave,
        Page::Info,
        Page::Settings,
        Page::Tools,
        Page::Diagnostics,
        Page::Favorites,
        Page::CheatTestA,
        Page::CheatTestB,
        Page::SlotNames,
    ];

    /// The pages the number keys jump to.
    const JUMP: [Page; 9] = [
        Page::Home,
        Page::Player,
        Page::Abilities,
        Page::Vehicle,
        Page::Weapons,
        Page::Spawn,
        Page::World,
        Page::Teleport,
        Page::Settings,
    ];

    fn name(self) -> &'static str {
        match self {
            Page::Home => "Mod menu",
            Page::Player => "Player",
            Page::Abilities => "Abilities",
            Page::Vehicle => "Vehicle",
            Page::VehicleLights => "Lights & alarm",
            Page::VehicleMore => "Car actions",
            Page::Spawn => "Spawn vehicle",
            Page::Weapons => "Weapons",
            Page::Money => "Money",
            Page::World => "World",
            Page::Environment => "Environment",
            Page::Teleport => "Teleport",
            Page::Slots => "Saved slots",
            Page::SlotSave => "Save a slot",
            Page::Info => "Info",
            Page::Settings => "Settings",
            Page::Tools => "Tools",
            Page::Diagnostics => "Diagnostics",
            Page::Favorites => "Favourites",
            Page::CheatTestA => "Cheat test 1-8",
            Page::CheatTestB => "Cheat test 9-16",
            Page::SlotNames => "Name bookmarks",
        }
    }

    /// What a row does.
    fn lines(self) -> &'static [Line] {
        match self {
            Page::Home => &[
                Line::Page("Player", Page::Player),
                Line::Page("Abilities", Page::Abilities),
                Line::Page("Vehicle", Page::Vehicle),
                Line::Page("Weapons", Page::Weapons),
                Line::Page("Spawn vehicle", Page::Spawn),
                Line::Page("World", Page::World),
                Line::Page("Teleport", Page::Teleport),
                Line::Page("Money", Page::Money),
                Line::Page("Info", Page::Info),
                Line::Page("Settings", Page::Settings),
            ],
            Page::Player => &[
                Line::Toggle("Invincible", Hold::Invincible),
                Line::Do("Refill health", Ask::Health),
                Line::Do("Heal and armour", Ask::Heal),
                Line::Slider("Wanted level", Slider::Wanted),
                Line::Do("Clear wanted level", Ask::ClearWanted),
                Line::Toggle("Never wanted", Hold::NeverWanted),
                Line::Toggle("Police ignore you", Hold::PoliceIgnore),
                Line::Slider("Max wanted level", Slider::MaxWanted),
                Line::Do("Clean up", Ask::CleanPlayer),
            ],
            Page::Abilities => &[
                Line::Toggle("Invisible", Hold::Invisible),
                Line::Toggle("No ragdoll", Hold::NoRagdoll),
                Line::Toggle("Everyone ignores you", Hold::IgnoreEveryone),
                Line::Toggle("No collision", Hold::NoCollision),
                Line::Toggle("Infinite stamina", Hold::Stamina),
                Line::Slider("Run speed", Slider::MoveRate),
                Line::Slider("Accuracy", Slider::Accuracy),
                Line::Do("Super jump", Ask::SuperJump),
                Line::Toggle("Flight", Hold::Flight),
                Line::Slider("Flight speed", Slider::FlightSpeed),
            ],
            Page::Vehicle => &[
                Line::Toggle("Vehicle invincible", Hold::VehicleInvincible),
                Line::Toggle("No tracking on cars", Hold::NoTracking),
                Line::Toggle("Tyres never burst", Hold::Tyres),
                Line::Toggle("Seatbelt", Hold::Seatbelt),
                Line::Do("Repair vehicle", Ask::Repair),
                Line::Do("Enter nearest car", Ask::EnterNearest),
                Line::Do("Explode car", Ask::ExplodeVehicle),
                Line::Page("Lights & alarm", Page::VehicleLights),
                Line::Page("Car actions", Page::VehicleMore),
            ],
            Page::VehicleLights => &[
                Line::Toggle("Lights", Hold::LightsOn),
                Line::Toggle("Full beam", Hold::FullBeam),
                Line::Toggle("Hazards", Hold::Hazards),
                Line::Toggle("Alarm", Hold::Alarm),
                Line::Toggle("Undriveable", Hold::Undriveable),
            ],
            Page::VehicleMore => &[
                Line::Do("Flip upright", Ask::FlipVehicle),
                Line::Do("Speed boost", Ask::BoostVehicle),
                Line::Do("Instant stop", Ask::StopVehicle),
                Line::Toggle("Engine on", Hold::EngineOn),
                Line::Toggle("Doors locked", Hold::DoorsLocked),
                Line::Do("Clean car", Ask::CleanVehicle),
                Line::Do("Bring nearest car", Ask::BringVehicle),
                Line::Do("Car to waypoint", Ask::VehicleToWaypoint),
            ],
            Page::Weapons => &[
                Line::Toggle("Infinite clip", Hold::InfiniteClip),
                Line::Do("Pistol", Ask::Weapon(0)),
                Line::Do("SMG", Ask::Weapon(1)),
                Line::Do("Carbine", Ask::Weapon(2)),
                Line::Do("Shotgun", Ask::Weapon(3)),
                Line::Do("Sniper", Ask::Weapon(4)),
            ],
            Page::Spawn => &[
                Line::Do("Spawn vehicle 1", Ask::Vehicle(0)),
                Line::Do("Spawn vehicle 2", Ask::Vehicle(1)),
                Line::Do("Spawn vehicle 3", Ask::Vehicle(2)),
                Line::Do("Spawn vehicle 4", Ask::Vehicle(3)),
                Line::Do("Spawn vehicle 5", Ask::Vehicle(4)),
                Line::Do("Spawn vehicle 6", Ask::Vehicle(5)),
                Line::Do("Spawn vehicle 7", Ask::Vehicle(6)),
                Line::Do("Spawn vehicle 8", Ask::Vehicle(7)),
                Line::Do("Spawn vehicle 9", Ask::Vehicle(8)),
            ],
            Page::Money => &[
                Line::Slider("Increase amount", Slider::CashIncrease),
                Line::Do("Increase spendable cash", Ask::IncreaseCash),
                Line::Do("Probe cash rows", Ask::ProbeCash),
                Line::Readout("Spendable total", Readout::Cash),
            ],
            Page::World => &[
                Line::Slider("Hour", Slider::Hour),
                Line::Do("Sunrise", Ask::SetTime(6, 0)),
                Line::Do("Noon", Ask::SetTime(12, 0)),
                Line::Do("Sunset", Ask::SetTime(19, 0)),
                Line::Do("Midnight", Ask::SetTime(0, 0)),
                Line::Toggle("Freeze time", Hold::ClockPaused),
                Line::Slider("Weather", Slider::Weather),
                Line::Do("Freeze weather", Ask::WeatherFreeze),
                Line::Do("Normal weather", Ask::WeatherClear),
                Line::Page("Environment", Page::Environment),
            ],
            Page::Environment => &[
                Line::Slider("Gravity", Slider::Gravity),
                Line::Slider("Game speed", Slider::TimeScale),
                Line::Slider("Ped density", Slider::Density),
                Line::Toggle("Stunt jumps", Hold::StuntJumps),
                Line::Do("Clear area 50 m", Ask::ClearArea),
                Line::Do("Explosion ahead", Ask::ExplosionAhead),
            ],
            Page::Teleport => &[
                Line::Do("Save position", Ask::SavePosition),
                Line::Do("Back to saved position", Ask::TeleportSaved),
                Line::Do("10 m ahead", Ask::Jump(10.0)),
                Line::Do("50 m ahead", Ask::Jump(50.0)),
                Line::Do("25 m up", Ask::JumpVertical(25.0)),
                Line::Do("25 m down", Ask::JumpVertical(-25.0)),
                Line::Do("To waypoint", Ask::Waypoint),
                Line::Page("Saved slots", Page::Slots),
            ],
            Page::Slots => &[
                Line::Do("Load slot 1", Ask::LoadSlot(1)),
                Line::Do("Load slot 2", Ask::LoadSlot(2)),
                Line::Do("Load slot 3", Ask::LoadSlot(3)),
                Line::Do("Load slot 4", Ask::LoadSlot(4)),
                Line::Do("Load slot 5", Ask::LoadSlot(5)),
                Line::Page("Save to a slot", Page::SlotSave),
                Line::Page("Rename bookmarks", Page::SlotNames),
            ],
            Page::SlotSave => &[
                Line::Do("Save slot 1", Ask::SaveSlot(1)),
                Line::Do("Save slot 2", Ask::SaveSlot(2)),
                Line::Do("Save slot 3", Ask::SaveSlot(3)),
                Line::Do("Save slot 4", Ask::SaveSlot(4)),
                Line::Do("Save slot 5", Ask::SaveSlot(5)),
            ],
            Page::Info => &[
                Line::Readout("Position", Readout::Position),
                Line::Readout("Time", Readout::Time),
                Line::Readout("Weather", Readout::Weather),
                Line::Readout("Wanted level", Readout::Wanted),
                Line::Readout("Frame rate", Readout::Fps),
                Line::Readout("Saved position", Readout::Saved),
                Line::Readout("Status", Readout::Status),
            ],
            Page::Settings => &[
                Line::Setting("Spawn distance", Setting::SpawnDistance),
                Line::Setting("Spawn inside", Setting::SpawnInside),
                Line::Setting("Spawn invincible", Setting::SpawnInvincible),
                Line::Readout("Spawner", Readout::Spawner),
                Line::Readout("Config file", Readout::ConfigPath),
                Line::Do("Reset settings", Ask::ResetConfig),
                Line::Page("Cheat test", Page::CheatTestA),
                Line::Page("Tools", Page::Tools),
            ],
            Page::Tools => &[
                Line::Page("Diagnostics", Page::Diagnostics),
                Line::Page("Favourites & keys", Page::Favorites),
                Line::Do("Clean state", Ask::PanicReset),
                Line::Do("Fun preset", Ask::FunState),
            ],
            Page::Diagnostics => &[
                Line::Readout("Build", Readout::Build),
                Line::Readout("Installed", Readout::Status),
                Line::Readout("Last action", Readout::LastAction),
                Line::Readout("Config", Readout::ConfigPath),
                Line::Readout("Log", Readout::LogPath),
                Line::Readout("Log tail", Readout::LogTail),
            ],
            Page::Favorites => &[
                Line::Do("Refill health (F5)", Ask::Health),
                Line::Do("Flip car (F6)", Ask::FlipVehicle),
                Line::Do("To waypoint (F7)", Ask::Waypoint),
                Line::Do("Repair car (F8)", Ask::Repair),
                Line::Do("Panic reset (F9)", Ask::PanicReset),
            ],
            Page::CheatTestA => &[
                Line::Do("Run cheat 1", Ask::Probe(1)),
                Line::Do("Run cheat 2", Ask::Probe(2)),
                Line::Do("Run cheat 3", Ask::Probe(3)),
                Line::Do("Run cheat 4", Ask::Probe(4)),
                Line::Do("Run cheat 5", Ask::Probe(5)),
                Line::Do("Run cheat 6", Ask::Probe(6)),
                Line::Do("Run cheat 7", Ask::Probe(7)),
                Line::Do("Run cheat 8", Ask::Probe(8)),
                Line::Page("Cheats 9-16", Page::CheatTestB),
            ],
            Page::CheatTestB => &[
                Line::Do("Run cheat 9", Ask::Probe(9)),
                Line::Do("Run cheat 10", Ask::Probe(10)),
                Line::Do("Run cheat 11", Ask::Probe(11)),
                Line::Do("Run cheat 12", Ask::Probe(12)),
                Line::Do("Run cheat 13", Ask::Probe(13)),
                Line::Do("Run cheat 14", Ask::Probe(14)),
                Line::Do("Run cheat 15", Ask::Probe(15)),
                Line::Do("Run cheat 16", Ask::Probe(16)),
            ],
            Page::SlotNames => &[
                Line::Setting("Name slot 1", Setting::RenameSlot(0)),
                Line::Setting("Name slot 2", Setting::RenameSlot(1)),
                Line::Setting("Name slot 3", Setting::RenameSlot(2)),
                Line::Setting("Name slot 4", Setting::RenameSlot(3)),
                Line::Setting("Name slot 5", Setting::RenameSlot(4)),
            ],
        }
    }
}

/// Spread over the pages: how tall the longest is (the nine spawns).
#[cfg(test)]
const MAX_ROWS: usize = 10;

/// Something the menu asks the game to do, in menu terms.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ask {
    Heal,
    Health,
    ClearWanted,
    Repair,
    SavePosition,
    TeleportSaved,
    Jump(f32),
    Vehicle(u32),
    SetTime(i32, i32),
    WeatherFreeze,
    WeatherClear,
    CleanPlayer,
    EnterNearest,
    ExplodeVehicle,
    FlipVehicle,
    BoostVehicle,
    StopVehicle,
    CleanVehicle,
    ClearArea,
    ExplosionAhead,
    Waypoint,
    JumpVertical(f32),
    LoadSlot(i32),
    SaveSlot(i32),
    ResetConfig,
    Probe(u32),
    ProbeCash,
    IncreaseCash,
    PanicReset,
    FunState,
    BringVehicle,
    VehicleToWaypoint,
    Weapon(u32),
    SuperJump,
}

/// A setting the menu keeps between runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    SpawnDistance,
    SpawnInside,
    SpawnInvincible,
    RenameSlot(usize),
}

/// What is shown at a row's right.
#[derive(Clone, PartialEq)]
enum Right {
    Nothing,
    Page,
    Toggle(bool),
    /// A slider's value, with arrows while picked.
    Value(String),
    /// A readout of the game.
    Shown(String),
}

/// One row of a page.
#[derive(Clone, Copy)]
enum Line {
    Page(&'static str, Page),
    Do(&'static str, Ask),
    Toggle(&'static str, Hold),
    Slider(&'static str, Slider),
    Setting(&'static str, Setting),
    Readout(&'static str, Readout),
}

/// Something of the game shown live.
#[derive(Clone, Copy)]
enum Readout {
    Position,
    Time,
    Weather,
    Wanted,
    Fps,
    Saved,
    Cash,
    Status,
    Spawner,
    ConfigPath,
    Build,
    LastAction,
    LogPath,
    LogTail,
}

/// Rows that ask twice before they run.
fn destructive(ask: Ask) -> bool {
    matches!(
        ask,
        Ask::ExplodeVehicle | Ask::ClearArea | Ask::ExplosionAhead
    )
}

/// The quick keys that work with the menu closed.
fn quick_action(vk: u16) -> Option<Action> {
    match vk {
        VK_F5 => Some(Action::RefillHealth),
        VK_F6 => Some(Action::FlipVehicle),
        VK_F7 => Some(Action::WaypointTeleport),
        VK_F8 => Some(Action::RepairVehicle),
        VK_F9 => Some(Action::PanicReset),
        _ => None,
    }
}

/// What is painted: the page's title, its rows, the row picked and the footer.
#[derive(Clone, PartialEq)]
struct View {
    title: &'static str,
    rows: Vec<(String, Right)>,
    at: usize,
    footer: String,
}

static MOD_KEYS: Mutex<Vec<u16>> = Mutex::new(Vec::new());

fn focused() -> bool {
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    process == std::process::id()
}

/// Starts the 10 ms key-polling thread (once), using the unhooked `GetAsyncKeyState`.
pub(crate) fn start_key_watcher(get_async_key_state: unsafe extern "system" fn(i32) -> i16) {
    static WATCH: std::sync::Once = std::sync::Once::new();
    WATCH.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("mod menu keys".into())
            .spawn(move || {
                let mut watched = vec![
                    VK_F4, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_BACK, VK_ESCAPE, VK_F5,
                    VK_F6, VK_F7, VK_F8, VK_F9, VK_1, VK_2, VK_3, VK_4, VK_5, VK_6, VK_7, VK_8,
                    VK_9,
                ];
                watched.extend(0x30..=0x39);
                watched.extend(0x41..=0x5A);
                watched.push(0x20);
                watched.sort_unstable();
                watched.dedup();
                let mut was = vec![false; watched.len()];
                loop {
                    std::thread::sleep(Duration::from_millis(10));
                    let ours = focused();
                    let flight_input = if ours && !MOD_MENU_OPEN.load(Ordering::Relaxed) {
                        [
                            (0x57, actions::FLIGHT_FORWARD),
                            (0x53, actions::FLIGHT_BACKWARD),
                            (0x41, actions::FLIGHT_LEFT),
                            (0x44, actions::FLIGHT_RIGHT),
                            (0x20, actions::FLIGHT_UP),
                            (0x11, actions::FLIGHT_DOWN),
                        ]
                        .into_iter()
                        .fold(0, |input, (vk, bit)| {
                            // SAFETY: direct call to real `user32!GetAsyncKeyState`.
                            if unsafe { get_async_key_state(vk) } < 0 {
                                input | bit
                            } else {
                                input
                            }
                        })
                    } else {
                        0
                    };
                    actions::set_flight_input(flight_input);
                    for (i, &vk) in watched.iter().enumerate() {
                        // SAFETY: direct call to real `user32!GetAsyncKeyState`.
                        let down = ours && unsafe { get_async_key_state(i32::from(vk)) } < 0;
                        let text_key = vk == 0x20 || (0x30..=0x5A).contains(&vk);
                        if down && !was[i] && (!text_key || MOD_MENU_OPEN.load(Ordering::Relaxed)) {
                            MOD_KEYS.lock().unwrap_or_else(|e| e.into_inner()).push(vk);
                        }
                        was[i] = down;
                    }
                }
            });
    });
}

struct ModMenu {
    /// The pages opened, the last being the one shown.
    stack: Vec<Page>,
    at: usize,
    /// What the last action said and when it did.
    said: (String, Option<Instant>),
    /// A destructive row waiting for a second Enter, and when it asked.
    confirm: Option<(usize, Instant)>,
    rename: Option<(usize, String)>,
    painted: Option<View>,
    buffers: Option<Buffers>,
    failed: bool,
}

impl ModMenu {
    fn new() -> Self {
        ModMenu {
            stack: vec![Page::Home],
            at: 0,
            said: (String::new(), None),
            confirm: None,
            rename: None,
            painted: None,
            buffers: None,
            failed: false,
        }
    }

    fn page(&self) -> Page {
        *self.stack.last().unwrap_or(&Page::Home)
    }

    fn open() -> bool {
        MOD_MENU_OPEN.load(Ordering::Relaxed)
    }

    fn step(&mut self, step: isize) {
        let n = self.page().lines().len() as isize;
        if n == 0 {
            return;
        }
        self.at = (self.at as isize + step).rem_euclid(n) as usize;
    }

    fn back(&mut self) -> bool {
        if self.stack.len() > 1 {
            self.stack.pop();
            self.at = 0;
            true
        } else {
            false
        }
    }

    fn say(&mut self, words: String) {
        self.said = (words, Some(Instant::now()));
    }

    /// Runs the row picked.
    fn activate(&mut self) {
        let lines = self.page().lines();
        let Some(line) = lines.get(self.at) else {
            return;
        };
        // The destructive rows ask twice, so a mis-key does not blow up the
        // car or clear the street around the player.
        if let Line::Do(_, ask) = *line
            && destructive(ask)
        {
            let now = Instant::now();
            let confirmed = self.confirm.is_some_and(|(at, when)| {
                at == self.at && now.duration_since(when) < Duration::from_secs(3)
            });
            if !confirmed {
                self.confirm = Some((self.at, now));
                self.say("PRESS ENTER AGAIN".to_owned());
                return;
            }
            self.confirm = None;
        }
        match *line {
            Line::Page(_, to) => {
                self.stack.push(to);
                self.at = 0;
            }
            Line::Do(_, ask) => {
                let said = match ask {
                    Ask::Heal => actions::ask(Action::Cheat(2)),
                    Ask::Health => actions::ask(Action::RefillHealth),
                    Ask::ClearWanted => actions::ask(Action::Wanted(0)),
                    Ask::Repair => actions::ask(Action::RepairVehicle),
                    Ask::SavePosition => actions::ask(Action::SavePosition),
                    Ask::TeleportSaved => actions::ask(Action::TeleportSaved),
                    Ask::Jump(metres) => actions::ask(Action::JumpAhead(metres)),
                    Ask::Vehicle(n) => actions::ask(Action::Cheat(7 + n)),
                    Ask::SetTime(hour, minute) => actions::ask(Action::ClockTime(hour, minute)),
                    Ask::WeatherFreeze => match actions::weather_info() {
                        Some((forced, _)) if forced >= 0 => {
                            actions::ask(Action::WeatherSet(forced as u32))
                        }
                        _ => "NO FORCED WEATHER".to_owned(),
                    },
                    Ask::WeatherClear => actions::ask(Action::WeatherClear),
                    Ask::CleanPlayer => actions::ask(Action::CleanPlayer),
                    Ask::EnterNearest => actions::ask(Action::EnterNearestVehicle),
                    Ask::ExplodeVehicle => actions::ask(Action::ExplodeVehicle),
                    Ask::FlipVehicle => actions::ask(Action::FlipVehicle),
                    Ask::BoostVehicle => actions::ask(Action::BoostVehicle),
                    Ask::StopVehicle => actions::ask(Action::StopVehicle),
                    Ask::CleanVehicle => actions::ask(Action::CleanVehicle),
                    Ask::ClearArea => actions::ask(Action::ClearArea),
                    Ask::ExplosionAhead => actions::ask(Action::ExplosionAhead),
                    Ask::Waypoint => actions::ask(Action::WaypointTeleport),
                    Ask::JumpVertical(metres) => actions::ask(Action::JumpVertical(metres)),
                    Ask::LoadSlot(n) => actions::ask(Action::LoadSlot(n)),
                    Ask::SaveSlot(n) => actions::ask(Action::SaveSlot(n)),
                    Ask::ResetConfig => {
                        let _ = crate::config::reset();
                        "SETTINGS RESET".to_owned()
                    }
                    Ask::Probe(n) => actions::ask(Action::CheatProbe(n)),
                    Ask::ProbeCash => actions::ask(Action::ProbeCash),
                    Ask::IncreaseCash => {
                        actions::ask(Action::IncreaseMoney(crate::config::get().cash_increase))
                    }
                    Ask::PanicReset => actions::ask(Action::PanicReset),
                    Ask::FunState => actions::ask(Action::FunState),
                    Ask::BringVehicle => actions::ask(Action::BringVehicle),
                    Ask::VehicleToWaypoint => actions::ask(Action::VehicleToWaypoint),
                    Ask::Weapon(index) => actions::ask(Action::SelectWeapon(index)),
                    Ask::SuperJump => actions::ask(Action::SuperJump),
                };
                self.say(said);
            }
            Line::Setting(_, setting) => {
                let said = match setting {
                    Setting::SpawnDistance => {
                        let config = crate::config::get();
                        let step = (config.spawn_step() + 1) % 3;
                        let distance = [5.0, 25.0, 50.0][step];
                        crate::config::update(|c| c.spawn_distance = distance);
                        format!("SPAWN {distance:.0}M")
                    }
                    Setting::SpawnInside => {
                        let config = crate::config::get();
                        let on = !config.spawn_inside;
                        crate::config::update(|c| c.spawn_inside = on);
                        if on {
                            "SPAWN INSIDE ON".to_owned()
                        } else {
                            "SPAWN INSIDE OFF".to_owned()
                        }
                    }
                    Setting::SpawnInvincible => {
                        let config = crate::config::get();
                        let on = !config.spawn_invincible;
                        crate::config::update(|c| c.spawn_invincible = on);
                        if on {
                            "SPAWN INVINCIBLE ON".to_owned()
                        } else {
                            "SPAWN INVINCIBLE OFF".to_owned()
                        }
                    }
                    Setting::RenameSlot(index) => {
                        let name = crate::config::get().slot_names[index].clone();
                        self.rename = Some((index, name));
                        "TYPE NAME; ENTER SAVES, ESC CANCELS".to_owned()
                    }
                };
                self.say(said);
            }
            Line::Toggle(_, hold) => {
                let said = actions::set_hold(hold, !actions::hold(hold));
                self.say(said);
            }
            Line::Slider(_, slider) => {
                let said = match slider {
                    Slider::Wanted => {
                        actions::ask(Action::Wanted(actions::wanted_level().unwrap_or(0) as i32))
                    }
                    Slider::Hour => {
                        let hour = actions::clock_time().map_or(12, |(h, _, _)| h);
                        actions::ask(Action::ClockHour(hour))
                    }
                    Slider::Weather => {
                        let index = actions::weather_info().map_or(0, |(forced, _)| forced.max(0));
                        actions::ask(Action::WeatherSet(index as u32))
                    }
                    Slider::MaxWanted => {
                        actions::ask(Action::SetMaxWanted(crate::config::get().max_wanted))
                    }
                    Slider::Accuracy => {
                        actions::ask(Action::SetAccuracy(crate::config::get().accuracy))
                    }
                    Slider::MoveRate => {
                        actions::ask(Action::SetMoveRate(crate::config::get().move_rate))
                    }
                    Slider::FlightSpeed => "FLIGHT SPEED SET".to_owned(),
                    Slider::Gravity => {
                        actions::ask(Action::SetGravity(crate::config::get().gravity))
                    }
                    Slider::TimeScale => {
                        actions::ask(Action::SetTimeScale(crate::config::get().time_scale))
                    }
                    Slider::Density => {
                        actions::ask(Action::SetDensity(crate::config::get().density))
                    }
                    Slider::CashIncrease => "INCREASE AMOUNT SET".to_owned(),
                };
                self.say(said);
            }
            Line::Readout(..) => {}
        }
    }

    /// Left/Right on the row picked: a slider's value, one step.
    fn slide(&mut self, step: isize) {
        let lines = self.page().lines();
        let Some(line) = lines.get(self.at) else {
            return;
        };
        let said = match *line {
            Line::Setting(_, Setting::SpawnDistance) => {
                let now = crate::config::get().spawn_step() as isize;
                let next = (now + step).rem_euclid(3);
                let distance = [5.0, 25.0, 50.0][next as usize];
                crate::config::update(|c| c.spawn_distance = distance);
                format!("SPAWN {distance:.0}M")
            }
            Line::Setting(..)
            | Line::Do(..)
            | Line::Toggle(..)
            | Line::Page(..)
            | Line::Readout(..) => {
                return;
            }
            Line::Slider(_, slider) => match slider {
                Slider::Wanted => {
                    let now = actions::wanted_level().unwrap_or(0) as isize;
                    let level = (now + step).rem_euclid(7);
                    actions::ask(Action::Wanted(level as i32))
                }
                Slider::Hour => {
                    let now = actions::clock_time().map_or(12, |(h, _, _)| h) as isize;
                    let hour = (now + step).rem_euclid(24) as i32;
                    actions::ask(Action::ClockHour(hour))
                }
                Slider::Weather => {
                    let count = actions::weather_info().map_or(9, |(_, count)| count) as isize;
                    let now =
                        actions::weather_info().map_or(0, |(forced, _)| forced.max(0)) as isize;
                    let next = if count <= 0 {
                        0
                    } else {
                        (now + step).rem_euclid(count)
                    };
                    actions::ask(Action::WeatherSet(next as u32))
                }
                Slider::MaxWanted => {
                    let now = crate::config::get().max_wanted as isize;
                    let level = (now + step).rem_euclid(6) as i32;
                    crate::config::update(|c| c.max_wanted = level);
                    actions::ask(Action::SetMaxWanted(level))
                }
                Slider::Accuracy => {
                    let now = crate::config::get().accuracy as isize;
                    let value = (now + step * 10).clamp(0, 100) as i32;
                    crate::config::update(|c| c.accuracy = value);
                    actions::ask(Action::SetAccuracy(value))
                }
                Slider::MoveRate => {
                    let now = crate::config::get().move_rate;
                    let rate = ((now * 10.0).round() as isize + step).clamp(10, 20) as f32 / 10.0;
                    crate::config::update(|c| c.move_rate = rate);
                    actions::ask(Action::SetMoveRate(rate))
                }
                Slider::FlightSpeed => {
                    let speed =
                        crate::config::step_flight_speed(crate::config::get().flight_speed, step);
                    crate::config::update(|c| c.flight_speed = speed);
                    format!("FLIGHT SPEED {speed}")
                }
                Slider::Gravity => {
                    let now = crate::config::get().gravity as isize;
                    let level = (now + step).rem_euclid(4) as i32;
                    crate::config::update(|c| c.gravity = level);
                    actions::ask(Action::SetGravity(level))
                }
                Slider::TimeScale => {
                    let now = crate::config::get().time_scale;
                    let scale = ((now * 10.0).round() as isize + step).clamp(5, 20) as f32 / 10.0;
                    crate::config::update(|c| c.time_scale = scale);
                    actions::ask(Action::SetTimeScale(scale))
                }
                Slider::Density => {
                    let now = crate::config::get().density;
                    let value = ((now * 10.0).round() as isize + step).clamp(0, 10) as f32 / 10.0;
                    crate::config::update(|c| c.density = value);
                    actions::ask(Action::SetDensity(value))
                }
                Slider::CashIncrease => {
                    let amount =
                        crate::config::step_cash_increase(crate::config::get().cash_increase, step);
                    crate::config::update(|c| c.cash_increase = amount);
                    format!("INCREASE +${amount}")
                }
            },
        };
        self.say(said);
    }

    /// A readout's words.
    fn readout(what: Readout) -> String {
        let dash = || "\u{2014}".to_owned();
        match what {
            Readout::Position => actions::raw_position()
                .map_or_else(dash, |p| format!("{:.0}, {:.0}, {:.0}", p[0], p[1], p[2])),
            Readout::Time => {
                actions::clock_time().map_or_else(dash, |(h, m, _)| format!("{h:02}:{m:02}"))
            }
            Readout::Weather => actions::weather_info()
                .and_then(|(forced, _)| {
                    if forced < 0 {
                        None
                    } else {
                        actions::weather_name(forced as u32)
                    }
                })
                .map_or_else(dash, str::to_owned),
            Readout::Wanted => actions::wanted_level().map_or_else(dash, |w| w.to_string()),
            Readout::Fps => {
                let fps = f64::from(FPS_TENTHS.load(Ordering::Relaxed)) / 10.0;
                if fps <= 0.0 {
                    dash()
                } else {
                    format!("{fps:.0} fps")
                }
            }
            Readout::Saved => actions::saved_position()
                .map_or_else(dash, |(x, y, z)| format!("{x:.0}, {y:.0}, {z:.0}")),
            Readout::Cash => actions::cash().map_or_else(dash, |cash| format!("${cash}")),
            Readout::Spawner => {
                if std::env::var("VICTORY_SPAWN").ok().as_deref() == Some("1") {
                    "flagged on".to_owned()
                } else {
                    "off (unverified)".to_owned()
                }
            }
            Readout::ConfigPath => crate::config::path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(dash),
            Readout::Build => actions::build_line(),
            Readout::LastAction => {
                let last = actions::last_action();
                if last.is_empty() {
                    "nothing yet".to_owned()
                } else {
                    last
                }
            }
            Readout::LogPath => crate::hooks::log_path().display().to_string(),
            Readout::LogTail => crate::hooks::log_tail(1)
                .last()
                .cloned()
                .unwrap_or_else(dash),
            Readout::Status => {
                if actions::installed() {
                    "Installed".to_owned()
                } else {
                    actions::install_note()
                }
            }
        }
    }

    /// The page as the painter needs it.
    fn view(&self) -> View {
        let page = self.page();
        let footer = if let Some((_, name)) = &self.rename {
            format!("NAME: {name}_ | ENTER SAVE | ESC CANCEL")
        } else {
            match &self.said {
                (text, Some(when)) if !text.is_empty() && when.elapsed() < SAID_FOR => text.clone(),
                _ => format!("v{} ready", actions::VERSION),
            }
        };
        let config = crate::config::get();
        let rows = page
            .lines()
            .iter()
            .map(|line| match *line {
                Line::Page(label, _) => (label.to_owned(), Right::Page),
                Line::Do(_, Ask::LoadSlot(n)) if (1..=crate::config::SLOTS as i32).contains(&n) => {
                    (
                        format!("Load {}", config.slot_names[n as usize - 1]),
                        Right::Nothing,
                    )
                }
                Line::Do(_, Ask::SaveSlot(n)) if (1..=crate::config::SLOTS as i32).contains(&n) => {
                    (
                        format!("Save {}", config.slot_names[n as usize - 1]),
                        Right::Nothing,
                    )
                }
                Line::Do(label, _) => (label.to_owned(), Right::Nothing),
                Line::Toggle(label, hold) => (label.to_owned(), Right::Toggle(actions::hold(hold))),
                Line::Slider(label, slider) => {
                    (label.to_owned(), Right::Value(slider_value(slider)))
                }
                Line::Readout(label, what) => (label.to_owned(), Right::Shown(Self::readout(what))),
                Line::Setting(label, Setting::RenameSlot(index)) => {
                    let name = self
                        .rename
                        .as_ref()
                        .filter(|(editing, _)| *editing == index)
                        .map_or_else(
                            || config.slot_names[index].clone(),
                            |(_, name)| name.clone(),
                        );
                    (label.to_owned(), Right::Value(name))
                }
                Line::Setting(label, setting) => {
                    (label.to_owned(), Right::Value(setting_value(setting)))
                }
            })
            .collect();
        View {
            title: page.name(),
            rows,
            at: self.at,
            footer,
        }
    }

    fn frame(&mut self) {
        if !actions::enabled() {
            return;
        }
        // What the title last did replaces the "queued" line with the result.
        let last = actions::last_action();
        if !last.is_empty() && last != self.said.0 {
            self.said = (last, Some(Instant::now()));
        }
        let pressed = {
            let mut keys = MOD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *keys)
        };
        for vk in pressed {
            let open = Self::open();
            if vk == VK_F4 {
                if open {
                    self.hide();
                } else {
                    self.show();
                }
                continue;
            }
            if !open {
                // Quick keys work while the menu is closed, which is when a
                // trainer is actually used.
                if let Some(action) = quick_action(vk) {
                    let _ = actions::ask(action);
                }
                continue;
            }
            if self.rename.is_some() {
                self.rename_key(vk);
                continue;
            }
            match vk {
                VK_ESCAPE => self.hide(),
                VK_BACK => {
                    if !self.back() {
                        self.hide();
                    }
                }
                VK_1 => self.jump(0),
                VK_2 => self.jump(1),
                VK_3 => self.jump(2),
                VK_4 => self.jump(3),
                VK_5 => self.jump(4),
                VK_6 => self.jump(5),
                VK_7 => self.jump(6),
                VK_8 => self.jump(7),
                VK_9 => self.jump(8),
                VK_UP => self.step(-1),
                VK_DOWN => self.step(1),
                VK_LEFT => self.slide(-1),
                VK_RIGHT => self.slide(1),
                VK_RETURN => self.activate(),
                _ => {}
            }
        }
    }

    /// Opens the menu on the page it was left on.
    fn show(&mut self) {
        MOD_MENU_OPEN.store(true, Ordering::Relaxed);
        self.said.0.clear();
        let saved = crate::config::get().last_page;
        self.stack = vec![Page::Home, *Page::ALL.get(saved).unwrap_or(&Page::Home)];
        self.at = 0;
    }

    /// Closes the menu and remembers the page.
    fn hide(&mut self) {
        MOD_MENU_OPEN.store(false, Ordering::Relaxed);
        self.rename = None;
        self.said.0.clear();
        if let Some(page) = self.stack.last()
            && let Some(index) = Page::ALL.iter().position(|candidate| candidate == page)
        {
            crate::config::update(|config| config.last_page = index);
        }
    }

    /// Jumps to one of the number-key pages.
    fn jump(&mut self, index: usize) {
        if let Some(page) = Page::JUMP.get(index).copied() {
            self.stack = vec![Page::Home, page];
            self.at = 0;
            self.said.0.clear();
        }
    }

    fn rename_key(&mut self, vk: u16) {
        match vk {
            VK_ESCAPE => {
                self.rename = None;
                self.say("RENAME CANCELLED".to_owned());
            }
            VK_RETURN => {
                let Some((index, name)) = self.rename.take() else {
                    return;
                };
                if name.trim().is_empty() {
                    self.rename = Some((index, name));
                    self.say("NAME CANNOT BE EMPTY".to_owned());
                    return;
                }
                crate::config::update(|config| config.slot_names[index] = name.clone());
                self.say(format!("BOOKMARK {} RENAMED", index + 1));
            }
            VK_BACK => {
                if let Some((_, name)) = self.rename.as_mut() {
                    name.pop();
                }
            }
            0x20 => self.append_name_char(' '),
            0x30..=0x39 => self.append_name_char(vk as u8 as char),
            0x41..=0x5A => self.append_name_char((vk as u8 as char).to_ascii_lowercase()),
            _ => {}
        }
    }

    fn append_name_char(&mut self, ch: char) {
        if let Some((_, name)) = self.rename.as_mut()
            && name.len() < 20
        {
            name.push(ch);
        }
    }

    fn record_copy(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
        slot: usize,
    ) -> bool {
        let scale = (height * 1000 / 1080).clamp(600, 3000);
        if self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.format, b.scale) != (format, scale))
        {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(device, format, scale);
            self.failed = self.buffers.is_none();
            self.painted = None;
        }
        let view = self.view();
        let Some(buffers) = &mut self.buffers else {
            return false;
        };
        if self.painted.as_ref() != Some(&view) {
            buffers.write(&view, slot);
            self.painted = Some(view);
        }
        let (w, h) = size(scale);
        let margin = 24 * scale / 1000;
        let (w, h) = (
            w.min(width.saturating_sub(margin)),
            h.min(height.saturating_sub(margin)),
        );
        // SAFETY: `list` is open and `back` is a live swap-chain buffer in PRESENT state.
        unsafe {
            list.ResourceBarrier(&[transition(
                back,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            if std::mem::take(&mut buffers.fresh) {
                if std::mem::replace(&mut buffers.used, true) {
                    list.ResourceBarrier(&[transition(
                        &buffers.card,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
                list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                list.ResourceBarrier(&[transition(
                    &buffers.card,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: size(scale).0,
                            Height: size(scale).1,
                            Depth: 1,
                            RowPitch: buffers.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let part = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            list.CopyTextureRegion(&to, margin, margin, 0, &from, Some(&part));
            list.ResourceBarrier(&[transition(
                back,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
        }
        true
    }
}

/// A slider's value, as the menu shows it.
fn slider_value(slider: Slider) -> String {
    match slider {
        Slider::Wanted => actions::wanted_level().map_or("?".to_owned(), |w| w.to_string()),
        Slider::Hour => {
            actions::clock_time().map_or("?".to_owned(), |(h, _, _)| format!("{h:02}:00"))
        }
        Slider::Weather => actions::weather_info()
            .and_then(|(forced, _)| {
                if forced < 0 {
                    None
                } else {
                    actions::weather_name(forced as u32)
                }
            })
            .map_or("None".to_owned(), str::to_owned),
        Slider::MaxWanted => crate::config::get().max_wanted.to_string(),
        Slider::Accuracy => crate::config::get().accuracy.to_string(),
        Slider::MoveRate => format!("{:.1}x", crate::config::get().move_rate),
        Slider::FlightSpeed => crate::config::get().flight_speed.to_string(),
        Slider::Gravity => crate::config::get().gravity.to_string(),
        Slider::TimeScale => format!("{:.1}x", crate::config::get().time_scale),
        Slider::Density => format!("{:.1}", crate::config::get().density),
        Slider::CashIncrease => format!("+${}", crate::config::get().cash_increase),
    }
}

/// A setting's value, as the menu shows it.
fn setting_value(setting: Setting) -> String {
    let config = crate::config::get();
    match setting {
        Setting::SpawnDistance => format!("{:.0} m", config.spawn_distance),
        Setting::SpawnInside => if config.spawn_inside { "ON" } else { "OFF" }.to_owned(),
        Setting::SpawnInvincible => if config.spawn_invincible { "ON" } else { "OFF" }.to_owned(),
        Setting::RenameSlot(index) => config.slot_names[index].clone(),
    }
}

/// The box painted in the format's bytes, `pitch` bytes a row; `scale` in
/// thousandths of 1080 lines.
fn paint(view: &View, format: DXGI_FORMAT, scale: u32, pitch: usize) -> Option<Vec<u8>> {
    let (w, h) = size(scale);
    let bytes = pixel(format, TEXT)?.len();
    let k = scale as f32 / 1000.0;
    let s = |v: u32| (v as f32 * k) as i32;
    let mut c = Canvas {
        w,
        h,
        px: vec![rgb(BODY_LOW); (w * h) as usize],
    };
    // Body: a dark gradient top to bottom.
    for y in 0..h {
        let row = mix(rgb(BODY_TOP), rgb(BODY_LOW), y as f32 / h as f32);
        for x in 0..w {
            c.px[(y * w + x) as usize] = row;
        }
    }
    // Header: rose into violet, left to right, a light sheen on its top half.
    let header = (s(HEADER) as u32).min(h);
    for y in 0..header {
        let sheen = (1.0 - y as f32 / header as f32 * 2.0).max(0.0) * 0.12;
        for x in 0..w {
            let p = mix(rgb(ROSE), rgb(VIOLET), x as f32 / w as f32);
            c.px[(y * w + x) as usize] = mix(p, [1.0; 3], sheen);
        }
    }
    let pen = Pen::new(w, h)?;
    let white = [1.0; 3];
    let say = |c: &mut Canvas,
               text: &str,
               x: i32,
               y: i32,
               px: i32,
               bold: bool,
               colour: [f32; 3],
               alpha: f32,
               right: bool| {
        pen.write(
            c,
            Words {
                text,
                x,
                y,
                px,
                bold,
                colour,
                alpha,
                right,
            },
        )
    };
    say(
        &mut c,
        "Victory",
        s(PAD),
        s(8),
        s(34),
        true,
        white,
        1.0,
        false,
    );
    say(
        &mut c,
        view.title,
        s(WIDTH - PAD),
        s(14),
        s(17),
        true,
        white,
        0.92,
        true,
    );
    say(
        &mut c,
        "F4 close  \u{b7}  Backspace back",
        s(WIDTH - PAD),
        s(42),
        s(13),
        false,
        white,
        0.78,
        true,
    );
    // Rows.
    let top = header as i32 + s(10);
    let first = view.at.saturating_sub(ROWS as usize - 1);
    for (n, (label, right_side)) in view.rows.iter().enumerate().skip(first).take(ROWS as usize) {
        let y = top + (n - first) as i32 * s(ROW);
        let picked = n == view.at;
        if picked {
            // A glow band, strongest on the left, and the rose bar.
            for yy in y..y + s(ROW) {
                for x in 0..w as i32 {
                    c.blend(x, yy, rgb(ROSE), 0.30 * (1.0 - x as f32 / w as f32) + 0.06);
                }
            }
            c.round_rect(
                s(6) as f32,
                (y + s(7)) as f32,
                s(4) as f32,
                (s(ROW) - s(14)) as f32,
                s(2) as f32,
                rgb(ROSE),
                1.0,
            );
        }
        let colour = if picked { rgb(TEXT) } else { rgb(DIM) };
        say(
            &mut c,
            label,
            s(PAD + 8),
            y + s(7),
            s(18),
            picked,
            colour,
            1.0,
            false,
        );
        let right = s(WIDTH - PAD);
        match right_side {
            Right::Toggle(on) => {
                let (pw, ph) = (s(46) as f32, s(22) as f32);
                c.round_rect(
                    right as f32 - pw,
                    (y + s(7)) as f32,
                    pw,
                    ph,
                    ph / 2.0,
                    if *on { rgb(ON) } else { rgb(OFF) },
                    1.0,
                );
                let tag = if *on { "ON" } else { "OFF" };
                let ink = if *on { rgb(BODY_LOW) } else { rgb(DIM) };
                say(
                    &mut c,
                    tag,
                    right - s(if *on { 14 } else { 11 }),
                    y + s(10),
                    s(12),
                    true,
                    ink,
                    1.0,
                    true,
                );
            }
            Right::Page => {
                say(
                    &mut c,
                    "\u{203a}",
                    right,
                    y + s(2),
                    s(26),
                    false,
                    colour,
                    1.0,
                    true,
                );
            }
            Right::Value(value) => {
                let text = if picked {
                    format!("\u{2039} {value} \u{203a}")
                } else {
                    value.clone()
                };
                say(
                    &mut c,
                    &text,
                    right - s(4),
                    y + s(10),
                    s(15),
                    picked,
                    if picked { rgb(TEXT) } else { rgb(DIM) },
                    1.0,
                    true,
                );
            }
            Right::Shown(value) => {
                say(
                    &mut c,
                    value,
                    right - s(4),
                    y + s(10),
                    s(14),
                    false,
                    rgb(DIM),
                    1.0,
                    true,
                );
            }
            Right::Nothing => {}
        }
    }
    // Footer: a thin rule and what the last action said.
    let foot = top + ROWS as i32 * s(ROW) + s(6);
    let span = (w as i32 - 2 * s(PAD)).max(1);
    for x in s(PAD)..(w as i32 - s(PAD)) {
        c.blend(
            x,
            foot,
            mix(rgb(ROSE), rgb(VIOLET), (x - s(PAD)) as f32 / span as f32),
            0.7,
        );
    }
    c.round_rect(
        s(PAD) as f32,
        (foot + s(17)) as f32,
        s(8) as f32,
        s(8) as f32,
        s(4) as f32,
        rgb(ON),
        1.0,
    );
    say(
        &mut c,
        &view.footer,
        s(PAD + 16),
        foot + s(11),
        s(14),
        false,
        rgb(DIM),
        1.0,
        false,
    );
    // In the format's bytes.
    let mut out = vec![0u8; pitch * h as usize];
    for y in 0..h {
        for x in 0..w {
            let p = c.px[(y * w + x) as usize].map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            let at = y as usize * pitch + x as usize * bytes;
            out[at..at + bytes].copy_from_slice(&pixel(format, p)?);
        }
    }
    Some(out)
}

struct GpuCtx {
    device_raw: usize,
    device: ID3D12Device,
    allocators: Vec<ID3D12CommandAllocator>,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    event: HANDLE,
    fence_values: [u64; UPLOADS],
    next_fence: u64,
    slot: usize,
}

// SAFETY: accessed only under the overlay mutex.
unsafe impl Send for GpuCtx {}

impl Drop for GpuCtx {
    fn drop(&mut self) {
        self.wait_all();
        if !self.event.is_invalid() {
            // SAFETY: owned event handle created by CreateEventW.
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

impl GpuCtx {
    fn new(device: ID3D12Device) -> Option<Self> {
        let device_raw = device.as_raw() as usize;
        let mut allocators = Vec::with_capacity(UPLOADS);
        for _ in 0..UPLOADS {
            // SAFETY: live D3D12 device.
            let alloc = unsafe {
                device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .ok()?
            };
            allocators.push(alloc);
        }
        // SAFETY: creating one direct command list and closing it immediately.
        let list: ID3D12GraphicsCommandList = unsafe {
            device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocators[0], None)
                .ok()?
        };
        // SAFETY: freshly created open list.
        unsafe { list.Close().ok()? }
        // SAFETY: plain fence creation.
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()? };
        // SAFETY: plain unnamed auto-reset event.
        let event = unsafe { CreateEventW(None, false, false, None).ok()? };
        Some(GpuCtx {
            device_raw,
            device,
            allocators,
            list,
            fence,
            event,
            fence_values: [0; UPLOADS],
            next_fence: 0,
            slot: 0,
        })
    }

    fn wait_for(&self, value: u64) {
        if value == 0 {
            return;
        }
        // SAFETY: live fence and event handle.
        unsafe {
            if self.fence.GetCompletedValue() < value
                && self.fence.SetEventOnCompletion(value, self.event).is_ok()
            {
                let _ = WaitForSingleObject(self.event, INFINITE) == WAIT_OBJECT_0;
            }
        }
    }

    fn wait_all(&self) {
        let max_val = self.fence_values.iter().copied().max().unwrap_or(0);
        self.wait_for(max_val);
    }
}

pub(crate) struct Overlay {
    menu: ModMenu,
    gpu: Option<GpuCtx>,
    fps_since: Instant,
    fps_frames: u32,
}

impl Overlay {
    fn new() -> Self {
        Overlay {
            menu: ModMenu::new(),
            gpu: None,
            fps_since: Instant::now(),
            fps_frames: 0,
        }
    }

    pub(crate) fn on_present(
        &mut self,
        queue: &ID3D12CommandQueue,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        self.fps_frames += 1;
        let elapsed = self.fps_since.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let fps = f64::from(self.fps_frames) / elapsed.as_secs_f64();
            FPS_TENTHS.store((fps * 10.0).round() as u32, Ordering::Relaxed);
            self.fps_since = Instant::now();
            self.fps_frames = 0;
        }

        self.menu.frame();
        if !actions::enabled() || self.menu.failed || !ModMenu::open() {
            return;
        }

        let mut dev: Option<ID3D12Device> = None;
        // SAFETY: querying the device that owns the command queue.
        if unsafe { queue.GetDevice(&mut dev) }.is_err() {
            return;
        }
        let Some(device) = dev else {
            return;
        };
        let dev_raw = device.as_raw() as usize;

        if self.gpu.as_ref().is_none_or(|g| g.device_raw != dev_raw) {
            self.menu.buffers = None;
            self.menu.painted = None;
            self.gpu = GpuCtx::new(device);
        }
        let Some(gpu) = &mut self.gpu else {
            return;
        };

        gpu.slot = (gpu.slot + 1) % UPLOADS;
        gpu.wait_for(gpu.fence_values[gpu.slot]);

        // SAFETY: allocator `gpu.slot` is idle on the GPU.
        unsafe {
            if gpu.allocators[gpu.slot].Reset().is_err() {
                return;
            }
            if gpu.list.Reset(&gpu.allocators[gpu.slot], None).is_err() {
                return;
            }
        }

        let recorded = self.menu.record_copy(
            &gpu.device,
            &gpu.list,
            back,
            (width, height),
            format,
            gpu.slot,
        );

        // SAFETY: `gpu.list` is open; close it before submitting (or discarding).
        if unsafe { gpu.list.Close() }.is_err() || !recorded {
            return;
        }

        let cmd_list: Option<ID3D12CommandList> = gpu.list.cast().ok();
        let Some(cmd_list) = cmd_list else {
            return;
        };
        // SAFETY: `cmd_list` is closed and belongs to `queue`'s device.
        unsafe {
            queue.ExecuteCommandLists(&[Some(cmd_list)]);
            gpu.next_fence += 1;
            gpu.fence_values[gpu.slot] = gpu.next_fence;
            let _ = queue.Signal(&gpu.fence, gpu.next_fence);
        }
    }

    pub(crate) fn on_resize(&mut self) {
        if let Some(gpu) = &self.gpu {
            gpu.wait_all();
        }
        self.menu.buffers = None;
        self.menu.painted = None;
    }
}

pub(crate) static OVERLAY: Mutex<Option<Overlay>> = Mutex::new(None);

pub(crate) fn with_overlay(f: impl FnOnce(&mut Overlay)) {
    let mut guard = OVERLAY.lock().unwrap_or_else(|e| e.into_inner());
    let ov = guard.get_or_insert_with(Overlay::new);
    f(ov);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> View {
        View {
            title: "Player",
            rows: vec![
                ("Invincible".into(), Right::Toggle(true)),
                ("Wanted level".into(), Right::Value("2".into())),
                ("Vehicle".into(), Right::Page),
                ("Control".into(), Right::Toggle(false)),
                ("Time".into(), Right::Shown("12:04".into())),
                ("Status".into(), Right::Shown("Installed".into())),
            ],
            at: 1,
            footer: "Wanted level 2".into(),
        }
    }

    /// Every page a row opens exists, every label fits the panel, and no page
    /// holds more rows than the box shows.
    #[test]
    fn pages_hold_together() {
        for page in Page::ALL {
            let lines = page.lines();
            assert!(lines.len() <= MAX_ROWS, "{} has too many rows", page.name());
            for line in lines {
                let label = match *line {
                    Line::Page(l, _)
                    | Line::Do(l, _)
                    | Line::Toggle(l, _)
                    | Line::Slider(l, _)
                    | Line::Setting(l, _)
                    | Line::Readout(l, _) => l,
                };
                assert!(label.len() <= 30, "label too long: {label}");
                match *line {
                    Line::Page(_, to) => assert!(Page::ALL.contains(&to)),
                    Line::Do(_, Ask::Vehicle(n)) => assert!(n < 9),
                    _ => {}
                }
            }
        }
    }

    /// The menu has the new options the player asked for.
    #[test]
    fn the_new_options_are_there() {
        let player: Vec<&str> = Page::Player.lines().iter().map(label).collect();
        let vehicle: Vec<&str> = Page::Vehicle.lines().iter().map(label).collect();
        let money: Vec<&str> = Page::Money.lines().iter().map(label).collect();
        let slots: Vec<&str> = Page::Slots.lines().iter().map(label).collect();
        let names: Vec<&str> = Page::SlotNames.lines().iter().map(label).collect();
        assert!(player.contains(&"Invincible"));
        assert!(player.contains(&"Police ignore you"));
        assert!(vehicle.contains(&"No tracking on cars"));
        assert!(vehicle.contains(&"Vehicle invincible"));
        assert!(money.contains(&"Increase amount"));
        assert!(money.contains(&"Increase spendable cash"));
        assert!(money.contains(&"Probe cash rows"));
        assert!(slots.contains(&"Rename bookmarks"));
        assert!(names.contains(&"Name slot 1"));
    }

    fn label(line: &Line) -> &'static str {
        match *line {
            Line::Page(l, _)
            | Line::Do(l, _)
            | Line::Toggle(l, _)
            | Line::Slider(l, _)
            | Line::Setting(l, _)
            | Line::Readout(l, _) => l,
        }
    }

    /// A page's view with placeholder right-hand values, for the layout
    /// snapshot and the navigation tests (no natives are called).
    fn page_view(page: Page) -> View {
        let rows = page
            .lines()
            .iter()
            .map(|line| match *line {
                Line::Page(label, _) => (label.to_owned(), Right::Page),
                Line::Do(label, _) => (label.to_owned(), Right::Nothing),
                Line::Toggle(label, _) => (label.to_owned(), Right::Toggle(false)),
                Line::Slider(label, slider) => {
                    (label.to_owned(), Right::Value(slider_value(slider)))
                }
                Line::Setting(label, setting) => {
                    (label.to_owned(), Right::Value(setting_value(setting)))
                }
                Line::Readout(label, _) => (label.to_owned(), Right::Shown(String::new())),
            })
            .collect();
        View {
            title: page.name(),
            rows,
            at: 0,
            footer: format!("v{} ready", actions::VERSION),
        }
    }

    fn fnv(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash
    }

    /// Every page paints to a stable picture in the memory format: the same
    /// view twice gives the same hash, and the pages are not all one image.
    #[test]
    fn every_page_paints_a_stable_snapshot() {
        let (w, _) = size(1000);
        let pitch = w as usize * 4;
        let mut hashes = Vec::new();
        for page in Page::ALL {
            let view = page_view(page);
            let first = paint(&view, DXGI_FORMAT_B8G8R8A8_UNORM, 1000, pitch)
                .unwrap_or_else(|| panic!("{} did not paint", page.name()));
            let second = paint(&view, DXGI_FORMAT_B8G8R8A8_UNORM, 1000, pitch).unwrap_or_default();
            assert_eq!(first.len(), second.len());
            assert_eq!(
                fnv(&first),
                fnv(&second),
                "{} is not deterministic",
                page.name()
            );
            assert!(fnv(&first) != 0);
            hashes.push(fnv(&first));
        }
        hashes.sort_unstable();
        hashes.dedup();
        assert!(hashes.len() >= 15, "pages share too many pictures");
    }

    /// A view paints in each swap-chain format: the picture is the panel's
    /// size, the header keeps its rose, and the body is dark.
    #[test]
    fn paints_in_every_format() {
        for format in [
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        ] {
            let (w, h) = size(1000);
            let bytes = pixel(format, TEXT).unwrap().len();
            let pitch = (w as usize * bytes).next_multiple_of(256);
            let out = paint(&sample(), format, 1000, pitch).unwrap();
            assert_eq!(out.len(), pitch * h as usize);
            // The header keeps its rose, and the body under it is dark (the
            // byte layout only compares directly in the 8-bit formats).
            let header = &out[(HEADER / 2) as usize * pitch..][..bytes];
            if matches!(format, DXGI_FORMAT_B8G8R8A8_UNORM) {
                assert!(header[2] > 180, "header not rose: {header:?}");
                let body = &out[(HEADER as usize + 2) * pitch + 380 * 4..][..bytes];
                assert!(
                    body.iter().take(3).all(|v| *v < 60),
                    "body not dark: {body:?}"
                );
            }
        }
    }

    /// A picture of the menu, for a look at the layout
    /// (`VICTORY_MENU_PREVIEW=preview.bmp cargo test preview -- --ignored`).
    #[test]
    #[ignore]
    fn preview() {
        let Some(path) = std::env::var_os("VICTORY_MENU_PREVIEW") else {
            return;
        };
        let (w, h) = size(1000);
        let pitch = (w as usize * 4).next_multiple_of(256);
        let out = paint(&sample(), DXGI_FORMAT_B8G8R8A8_UNORM, 1000, pitch).unwrap();
        let row = w as usize * 4;
        let size = 54 + row * h as usize;
        let mut bmp = Vec::with_capacity(size);
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&(size as u32).to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&(w as i32).to_le_bytes());
        bmp.extend_from_slice(&(-(h as i32)).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&32u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 24]);
        for y in 0..h as usize {
            bmp.extend_from_slice(&out[y * pitch..y * pitch + row]);
        }
        std::fs::write(path, bmp).unwrap();
    }

    #[test]
    fn half_encodes_the_values_the_formats_need() {
        assert_eq!(half(0.0), 0);
        assert_eq!(half(1.0), 0x3C00);
        assert_eq!(half(0.5), 0x3800);
    }

    #[test]
    fn selection_wraps_round_the_page() {
        let mut menu = ModMenu::new();
        menu.stack = vec![Page::Spawn];
        menu.step(-1);
        assert_eq!(menu.at, 8);
        menu.step(1);
        assert_eq!(menu.at, 0);
    }

    #[test]
    fn back_leaves_a_page_and_then_closes() {
        let mut menu = ModMenu::new();
        menu.stack.push(Page::Player);
        assert!(menu.back());
        assert_eq!(menu.page(), Page::Home);
        assert!(!menu.back());
    }

    #[test]
    fn the_footer_keeps_a_said_line_only_while_it_is_new() {
        let mut menu = ModMenu::new();
        menu.say("Cash $10,000".into());
        assert_eq!(menu.view().footer, "Cash $10,000");
        menu.said.1 = Some(Instant::now() - SAID_FOR - Duration::from_millis(1));
        assert_eq!(menu.view().footer, format!("v{} ready", actions::VERSION));
    }

    #[cfg(windows)]
    #[test]
    fn gpu_overlay_draws_the_panel_onto_the_back_buffer() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_HEAP_FLAG_NONE,
            D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK,
            D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_DESC,
            D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_PRESENT, D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION,
            D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        // SAFETY: creating an isolated D3D12 device/queue/texture for pixel readback verification.
        unsafe {
            let mut dev: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut dev).expect("D3D12CreateDevice");
            let device = dev.unwrap();
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");

            let (w, h) = (1280u32, 720u32);
            let tex_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                ..Default::default()
            };
            let mut back: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_PRESENT,
                    None,
                    &mut back,
                )
                .expect("CreateCommittedResource(back)");
            let back = back.unwrap();

            MOD_MENU_OPEN.store(true, Ordering::SeqCst);
            let mut overlay = Overlay::new();
            overlay.on_present(&queue, &back, (w, h), DXGI_FORMAT_R8G8B8A8_UNORM);
            MOD_MENU_OPEN.store(false, Ordering::SeqCst);

            let (box_w, box_h) = size((h * 1000 / 1080).clamp(600, 3000));
            let row_pitch = (box_w * 4).next_multiple_of(256);
            let rb_bytes = u64::from(row_pitch) * u64::from(box_h);
            let mut readback: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: rb_bytes,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .expect("CreateCommittedResource(readback)");
            let readback = readback.unwrap();

            let gpu = overlay
                .gpu
                .as_ref()
                .expect("overlay GPU context initialized");
            gpu.wait_all();
            gpu.allocators[0].Reset().expect("Reset allocator");
            gpu.list
                .Reset(&gpu.allocators[0], None)
                .expect("Reset list");
            gpu.list.ResourceBarrier(&[transition(
                &back,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: box_w,
                            Height: box_h,
                            Depth: 1,
                            RowPitch: row_pitch,
                        },
                    },
                },
            };
            let region = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: box_w,
                bottom: box_h,
                back: 1,
            };
            gpu.list
                .CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&region));
            gpu.list.Close().expect("Close readback list");
            let cmd: ID3D12CommandList = gpu.list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(cmd)]);
            let done_val = gpu.next_fence + 1;
            queue.Signal(&gpu.fence, done_val).expect("Signal");
            gpu.wait_for(done_val);

            let mut ptr: *mut c_void = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut ptr)).expect("Map readback");
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), rb_bytes as usize);
            let mut warm = 0usize;
            let mut dark = 0usize;
            for y in 0..box_h as usize {
                for x in 0..box_w as usize {
                    let px = &bytes[y * row_pitch as usize + x * 4..][..4];
                    if px[3] != 0 && px[0] > 150 {
                        warm += 1;
                    }
                    if px[3] != 0 && px[0] < 40 && px[1] < 40 {
                        dark += 1;
                    }
                }
            }
            readback.Unmap(0, None);
            assert!(warm > 1000, "expected rose header pixels, got {warm}");
            assert!(dark > 10_000, "expected the dark body, got {dark}");
        }
    }
}
