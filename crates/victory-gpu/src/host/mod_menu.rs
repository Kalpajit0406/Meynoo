//! The mod menu (F4): a standalone trainer menu for the title, drawn over
//! the game.
//!
//! F4 shows and hides it while our window has the focus; Up/Down pick a
//! row, Left/Right change the page, Enter runs the row picked, Backspace goes
//! back a page, Esc closes. The pages are PLAYER, VEHICLES, WORLD, TELEPORT
//! and INFO. Every action is only ever queued: the menu calls
//! `victory_loader::mod_menu_actions::ask`, and the title's own thread runs
//! it through the title's own functions (see that module). While it is shown
//! the title sees no keyboard (`crate::MOD_MENU_OPEN`, read by the input
//! module, as `SETTINGS_MENU_OPEN` is for the F1 menu).
//!
//! The menu is off unless `VICTORY_MOD_MENU=1` is set. When off, `new`
//! starts no key thread and `frame` and `draw` do nothing: nothing of it
//! runs. The box is drawn as the F1 menu's is: white text on a black box,
//! copied onto the swap chain's buffer — here in the top-left corner, so it
//! does not cover the middle of the picture — with the same glyphs
//! (`super::font`) and the same upload-buffer machinery.
//!
//! The rows are the title's own cheats and functions, not ours: heal and
//! armour are one cheat (2), the nine vehicles are cheats 7-15 in table
//! order (labelled `VEHICLE 1` to `VEHICLE 9`: which model each holds is the
//! title's own and is not known until it is tried), the wanted level, time
//! and weather are the title's own functions. No aimbot, triggerbot, ESP,
//! wallhack, aim-assist or any targeting or combat automation, at any depth:
//! there is nothing of that kind in this menu, and the loader module it
//! calls has none either.

use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_BACK, VK_DOWN, VK_ESCAPE, VK_F4, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::font::{colours, glyph};
use super::{Host, HostList, transition};
use victory_loader::mod_menu_actions as actions;

const GLYPH: (u32, u32) = (5, 7);
const CELL: (u32, u32) = (6, 9);
const SELECTION_MARKER: [u8; GLYPH.1 as usize] = [
    0b10000, 0b11000, 0b11110, 0b11111, 0b11110, 0b11000, 0b10000,
];
const COLUMNS: u32 = 48;
/// The rows the longest page holds (the nine vehicles).
const PAGE_ROWS: usize = 9;
/// Lines of the box: a title, a help line, a blank, the page tabs, the
/// rows, a blank, what the title last did, a note and a footer.
const LINES: u32 = PAGE_ROWS as u32 + 8;
const RIM: u32 = 4;
const UPLOADS: usize = 4;

/// The box's size in pixels.
const fn size(scale: u32) -> (u32, u32) {
    ((COLUMNS * CELL.0 + 2 * RIM) * scale, (LINES * CELL.1 + 2 * RIM) * scale)
}

fn lit(lines: &[String], x: u32, y: u32) -> bool {
    let (Some(x), Some(y)) = (x.checked_sub(RIM), y.checked_sub(RIM)) else {
        return false;
    };
    if x % CELL.0 >= GLYPH.0 || y % CELL.1 >= GLYPH.1 || x / CELL.0 >= COLUMNS {
        return false;
    }
    let Some(&c) = lines.get((y / CELL.1) as usize).and_then(|l| l.as_bytes().get((x / CELL.0) as usize)) else {
        return false;
    };
    // Only the leading `>` is a selection marker.
    let bitmap = if x < CELL.0 && c == b'>' { SELECTION_MARKER } else { glyph(c.to_ascii_uppercase()) };
    (bitmap[(y % CELL.1) as usize] >> (GLYPH.0 - 1 - x % CELL.0)) & 1 != 0
}

fn painted(lines: &[String], scale: u32, colours: [&[u8]; 2], pitch: usize) -> Vec<u8> {
    let (width, height) = size(scale);
    let bytes = colours[0].len();
    let mut out = vec![0; pitch * height as usize];
    for y in 0..height / scale {
        let top = pitch * (y * scale) as usize;
        for x in 0..width / scale {
            let colour = colours[usize::from(lit(lines, x, y))];
            for i in 0..scale {
                let at = top + (x * scale + i) as usize * bytes;
                out[at..at + bytes].copy_from_slice(colour);
            }
        }
        for i in 1..scale as usize {
            out.copy_within(top..top + pitch, top + i * pitch);
        }
    }
    out
}

struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
    /// The card's buffer was copied into before (it is in the copy-source state;
    /// at first it is in the common state, promoted by the first copy).
    used: bool,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (width, height) = size(scale);
        let pitch = (width * colours(format)?[0].len() as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        Some(Buffers { format, scale, pitch, uploads, card: card?, turn: 0, fresh: false, used: false })
    }

    fn write(&mut self, lines: &[String]) {
        let Some(colours) = colours(self.format) else { return };
        let picture = painted(lines, self.scale, colours, self.pitch as usize);
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of the picture's size, which the card read frames ago.
        unsafe { std::ptr::copy_nonoverlapping(picture.as_ptr(), self.uploads[self.turn].1, picture.len()) };
        self.fresh = true;
    }
}

/// A page of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Player,
    Vehicles,
    World,
    Teleport,
    Info,
}

impl Page {
    /// The pages, in the order Left/Right cycles them.
    const ALL: [Page; 5] = [Page::Player, Page::Vehicles, Page::World, Page::Teleport, Page::Info];

    fn name(self) -> &'static str {
        match self {
            Page::Player => "PLAYER",
            Page::Vehicles => "VEHICLES",
            Page::World => "WORLD",
            Page::Teleport => "TELEPORT",
            Page::Info => "INFO",
        }
    }

    /// The rows the page holds (the labels are built by [`ModMenu::lines`],
    /// with the values as they are now).
    fn rows(self) -> usize {
        match self {
            Page::Player => 5,
            Page::Vehicles => 9,
            Page::World => 5,
            Page::Teleport => 4,
            Page::Info => 7,
        }
    }
}

/// The keys pressed, gathered on a thread of their own every 10 ms: a frame
/// lasts 50 ms and more, and a short press would fall between two frames.
static MOD_KEYS: Mutex<Vec<u16>> = Mutex::new(Vec::new());

fn focused() -> bool {
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    process == std::process::id()
}

/// Starts the key thread (once). F4 toggles the menu; the rest navigate it.
fn watch_keys() {
    static WATCH: std::sync::Once = std::sync::Once::new();
    WATCH.call_once(|| {
        let _ = std::thread::Builder::new().name("mod menu keys".into()).spawn(|| {
            const WATCHED: [u16; 8] = [VK_F4, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_BACK, VK_ESCAPE];
            let mut was = [false; WATCHED.len()];
            loop {
                std::thread::sleep(Duration::from_millis(10));
                let ours = focused();
                for (i, &vk) in WATCHED.iter().enumerate() {
                    // SAFETY: a plain query.
                    let down = ours && unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
                    if down && !was[i] {
                        MOD_KEYS.lock().unwrap_or_else(|e| e.into_inner()).push(vk);
                    }
                    was[i] = down;
                }
            }
        });
    });
}

/// The menu of a presenter.
pub(super) struct ModMenu {
    page: Page,
    /// The row picked on the page.
    at: usize,
    /// What the last key did (a queued action, or a hint).
    note: String,
    /// The lines the buffer holds now.
    painted: Vec<String>,
    buffers: Option<Buffers>,
    failed: bool,
}

impl ModMenu {
    pub(super) fn new() -> ModMenu {
        if actions::enabled() {
            // Start the key thread now: F4 must be seen while the menu is closed.
            watch_keys();
        }
        ModMenu { page: Page::Player, at: 0, note: String::new(), painted: Vec::new(), buffers: None, failed: false }
    }

    fn enabled() -> bool {
        actions::enabled()
    }

    fn open() -> bool {
        crate::MOD_MENU_OPEN.load(Ordering::Relaxed)
    }

    /// The row picked, `step` (+1 / -1) from the one picked, round the ends.
    fn step(&mut self, step: isize) {
        let n = self.page.rows() as isize;
        if n == 0 {
            return;
        }
        self.at = (self.at as isize + step).rem_euclid(n) as usize;
    }

    /// The page `step` (+1 / -1) from the one shown, round the ends.
    fn switch_page(&mut self, step: isize) {
        let all = Page::ALL;
        let i = all.iter().position(|p| *p == self.page).unwrap_or(0);
        let n = all.len() as isize;
        self.page = all[(i as isize + step).rem_euclid(n) as usize];
        self.at = 0;
        self.note.clear();
    }

    /// Runs the row picked: queues the action (the loader's `ask` says what
    /// was queued) or, for a toggle, sets the flag. The Info page is display
    /// only.
    fn activate(&mut self) {
        match self.page {
            Page::Player => {
                let wanted = actions::wanted_level().unwrap_or(0) as i32;
                self.note = match self.at {
                    0 => actions::ask(actions::Action::Cheat(2)),
                    1 => {
                        if wanted >= 6 {
                            "ALREADY 6".to_owned()
                        } else {
                            actions::ask(actions::Action::Wanted(wanted + 1))
                        }
                    }
                    2 => {
                        if wanted <= 0 {
                            "ALREADY 0".to_owned()
                        } else {
                            actions::ask(actions::Action::Wanted(wanted - 1))
                        }
                    }
                    3 => actions::ask(actions::Action::Wanted(0)),
                    _ => actions::set_never_wanted(!actions::never_wanted()),
                };
            }
            Page::Vehicles => {
                self.note = actions::ask(actions::Action::Cheat(7 + self.at as u32));
            }
            Page::World => {
                self.note = match self.at {
                    0 | 1 => {
                        let Some((hour, _, _)) = actions::clock_time() else {
                            "CLOCK NOT FOUND".to_owned()
                        };
                        let next = if self.at == 0 { (hour + 1).rem_euclid(24) } else { (hour + 23).rem_euclid(24) };
                        actions::ask(actions::Action::ClockHour(next))
                    }
                    2 => actions::ask(actions::Action::ClockPause(!actions::clock_paused())),
                    3 => {
                        // The next weather after the one forced (the first, if
                        // none is forced), applied by name.
                        let forced = actions::weather_info().map_or(-1, |(f, _)| f);
                        let count = actions::weather_count().unwrap_or(9) as i32;
                        let next = if count <= 0 { 0 } else if forced < 0 { 0 } else { (forced + 1) % count };
                        actions::ask(actions::Action::WeatherSet(next as u32))
                    }
                    _ => actions::ask(actions::Action::WeatherClear),
                };
            }
            Page::Teleport => {
                self.note = match self.at {
                    0 => actions::ask(actions::Action::SavePosition),
                    1 => actions::ask(actions::Action::TeleportSaved),
                    2 => actions::ask(actions::Action::JumpAhead(10.0)),
                    _ => actions::ask(actions::Action::JumpAhead(50.0)),
                };
            }
            Page::Info => {
                self.note = "INFO ONLY".to_owned();
            }
        }
        self.note = self.note.chars().take(COLUMNS as usize).collect();
    }

    /// The page's rows, with the values as they are now.
    fn row_lines(&self) -> Vec<String> {
        let mut rows: Vec<String> = Vec::new();
        let picked = |at: usize, i: usize, label: &str| -> String {
            let mark = if at == i { '>' } else { ' ' };
            format!("{mark} {label}")
        };
        match self.page {
            Page::Player => {
                let wanted = actions::wanted_level().map_or("?".to_owned(), |w| w.to_string());
                let never = if actions::never_wanted() { "ON" } else { "OFF" };
                rows.push(picked(self.at, 0, "HEAL AND ARMOUR"));
                rows.push(picked(self.at, 1, &format!("WANTED +1 (NOW {wanted})")));
                rows.push(picked(self.at, 2, &format!("WANTED -1 (NOW {wanted})")));
                rows.push(picked(self.at, 3, "CLEAR WANTED"));
                rows.push(picked(self.at, 4, &format!("NEVER WANTED: {never}")));
            }
            Page::Vehicles => {
                for i in 1..=9 {
                    rows.push(picked(self.at, i - 1, &format!("VEHICLE {i}")));
                }
            }
            Page::World => {
                let hour = actions::clock_time().map_or("?".to_owned(), |(h, _, _)| format!("{h:02}"));
                let frozen = if actions::clock_paused() { "ON" } else { "OFF" };
                let weather = actions::weather_info()
                    .and_then(|(f, _)| if f < 0 { None } else { actions::weather_name(f as u32) })
                    .unwrap_or("NONE");
                rows.push(picked(self.at, 0, &format!("TIME +1 HOUR (NOW {hour}:00)")));
                rows.push(picked(self.at, 1, &format!("TIME -1 HOUR (NOW {hour}:00)")));
                rows.push(picked(self.at, 2, &format!("FREEZE TIME: {frozen}")));
                rows.push(picked(self.at, 3, &format!("WEATHER: {weather} (ENTER: NEXT)")));
                rows.push(picked(self.at, 4, "RELEASE WEATHER"));
            }
            Page::Teleport => {
                rows.push(picked(self.at, 0, "SAVE POSITION"));
                rows.push(picked(self.at, 1, "TELEPORT TO SAVED"));
                rows.push(picked(self.at, 2, "JUMP AHEAD 10M"));
                rows.push(picked(self.at, 3, "JUMP AHEAD 50M"));
            }
            Page::Info => {
                let pos = actions::raw_position()
                    .map_or("NO PLAYER".to_owned(), |p| format!("{:.0}, {:.0}, {:.0}", p[0], p[1], p[2]));
                let time = actions::clock_time().map_or("?".to_owned(), |(h, m, s)| format!("{h:02}:{m:02}:{s:02}"));
                let weather = actions::weather_info()
                    .and_then(|(f, _)| if f < 0 { None } else { actions::weather_name(f as u32) })
                    .unwrap_or("NONE");
                let wanted = actions::wanted_level().map_or("?".to_owned(), |w| w.to_string());
                let fps = f64::from(super::METER_FPS_TENTHS.load(Ordering::Relaxed)) / 10.0;
                let fps = if fps <= 0.0 { "-".to_owned() } else { format!("{fps:.1}") };
                let saved = actions::saved_position()
                    .map_or("NONE".to_owned(), |(x, y, z)| format!("{x:.0}, {y:.0}, {z:.0}"));
                let status = if actions::installed() { "INSTALLED".to_owned() } else { actions::install_note() };
                rows.push(format!("  POSITION (TITLE): {pos}"));
                rows.push(format!("  TIME: {time}"));
                rows.push(format!("  WEATHER: {weather}"));
                rows.push(format!("  WANTED: {wanted}"));
                rows.push(format!("  FPS: {fps}"));
                rows.push(format!("  SAVED: {saved}"));
                rows.push(format!("  STATUS: {status}"));
            }
        }
        rows
    }

    fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::with_capacity(LINES as usize);
        out.push(format!("MOD MENU - {}", self.page.name()));
        out.push("UP/DOWN PICK  LEFT/RIGHT PAGE  ENTER DOES IT".to_owned());
        out.push(String::new());
        let tabs = Page::ALL
            .iter()
            .map(|p| if *p == self.page { format!("[{}]", p.name()) } else { p.name().to_owned() })
            .collect::<Vec<_>>()
            .join(" ");
        out.push(tabs);
        out.extend(self.row_lines());
        while out.len() < 4 + PAGE_ROWS {
            out.push(String::new());
        }
        out.push(String::new());
        let last = actions::last_action();
        out.push(format!("LAST: {}", if last.is_empty() { "NOTHING YET" } else { &last }));
        out.push(if self.note.is_empty() { "ENTER RUNS THE ROW PICKED".to_owned() } else { self.note.clone() });
        out.push("F4 OR ESC CLOSES".to_owned());
        // Every line fits the box and uses the glyphs.
        out.into_iter().map(|l| l.chars().take(COLUMNS as usize).collect()).collect()
    }

    /// A frame was presented: the keys pressed since the last one.
    pub(super) fn frame(&mut self) {
        if !Self::enabled() {
            return;
        }
        let pressed = {
            let mut keys = MOD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *keys)
        };
        for vk in pressed {
            let open = Self::open();
            if vk == VK_F4 {
                crate::MOD_MENU_OPEN.store(!open, Ordering::Relaxed);
                self.note.clear();
                continue;
            }
            if !open {
                continue;
            }
            match vk {
                VK_ESCAPE => {
                    crate::MOD_MENU_OPEN.store(false, Ordering::Relaxed);
                    self.note.clear();
                }
                VK_UP => self.step(-1),
                VK_DOWN => self.step(1),
                VK_LEFT | VK_BACK => self.switch_page(-1),
                VK_RIGHT => self.switch_page(1),
                VK_RETURN => self.activate(),
                _ => {}
            }
        }
    }

    /// Records the copy of the box onto `back` (in the copy-destination state),
    /// in the top-left corner.
    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT) {
        if !Self::enabled() || self.failed || !Self::open() {
            return;
        }
        // Our own copies are not part of a recorded frame (the recorder is in diagnostics builds).
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = (height / 540).max(1);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, scale);
            self.failed = self.buffers.is_none();
            self.painted.clear();
        }
        let lines = self.lines();
        let Some(buffers) = &mut self.buffers else { return };
        if lines != self.painted {
            buffers.write(&lines);
            self.painted = lines;
        }
        let (w, h) = size(scale);
        let (w, h) = (w.min(width), h.min(height));
        let list = &list.list;
        // SAFETY: an open list and live resources; the box lies within both.
        unsafe {
            if std::mem::take(&mut buffers.fresh) {
                if std::mem::replace(&mut buffers.used, true) {
                    crate::barstat::rb(list, &[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                }
                list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                crate::barstat::rb(list, &[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: size(scale).0, Height: size(scale).1, Depth: 1, RowPitch: buffers.pitch },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&part));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every page's rows fit the box and use the glyphs, as the F1 menu's
    /// test holds for its lines.
    #[test]
    fn every_row_fits_the_box() {
        for page in Page::ALL {
            let menu = ModMenu { page, at: 0, note: String::new(), painted: Vec::new(), buffers: None, failed: false };
            for line in menu.lines() {
                assert!(line.chars().count() <= COLUMNS as usize, "too long: {line}");
                for c in line.chars() {
                    assert!(c == ' ' || (c.is_ascii() && glyph(c as u8) != glyph(b'#')), "{c:?} in {line}");
                }
            }
            assert_eq!(menu.lines().len(), LINES as usize);
        }
    }

    #[test]
    fn pages_cycle_round_the_ends() {
        let mut menu = ModMenu { page: Page::Player, at: 0, note: String::new(), painted: Vec::new(), buffers: None, failed: false };
        menu.switch_page(-1);
        assert_eq!(menu.page, Page::Info);
        menu.switch_page(1);
        assert_eq!(menu.page, Page::Player);
        menu.switch_page(1);
        assert_eq!(menu.page, Page::Vehicles);
    }

    #[test]
    fn rows_wrap_round_the_ends() {
        let mut menu = ModMenu { page: Page::Vehicles, at: 0, note: String::new(), painted: Vec::new(), buffers: None, failed: false };
        menu.step(-1);
        assert_eq!(menu.at, 8);
        menu.step(1);
        assert_eq!(menu.at, 0);
    }
}
