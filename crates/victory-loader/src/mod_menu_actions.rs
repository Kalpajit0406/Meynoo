//! A standalone trainer menu for the title, in the loader: the game's own
//! action functions, found by byte pattern, and its own deferred queue.
//!
//! The menu is a single-player trainer for a game the player owns, on their
//! own machine; the title has no multiplayer and no anti-cheat in this setup.
//! It is off unless `VICTORY_MOD_MENU=1` is set, and when off nothing of it
//! runs: no key thread, no hook, nothing drawn. The UI lives in
//! `victory-gpu` (`host/mod_menu.rs`); this file is the part that touches the
//! title: the patterns, the hook, the queue, and the calls into the title.
//!
//! # Mechanism (ProjectLeonida/mandy, `docs/mod-menu.md`, 2026-11-27)
//!
//! The title has its own 16-entry cheat table. A cheat is run by handing the
//! dispatcher a pointer to its number: 2 heals the player (and repairs their
//! vehicle), 3 raises the wanted level by one, 4 lowers it, 6 takes the next
//! weather in its cycle, 7-15 spawn nine vehicles. There is no separate heal
//! or armour function, and no never-wanted flag: never-wanted is a poll in
//! our code that clears the level whenever it rises.
//!
//! The other actions call the title's own functions directly, on the title's
//! own thread, through its own deferred queue (queue 4, the one its cheats go
//! through). The queue takes a `Closure` of four words: a data pointer, a
//! call, a copy and a drop. Our hook is the one call of the title's cheat
//! input function (`CheatsUpdate`, a step of its update): the call is
//! redirected to a thunk that runs our code first, then the original, and on
//! its return our code hands the queue the work the menu asked for. Every
//! action is therefore done by the title's own functions on the title's own
//! thread; the menu thread only ever queues.
//!
//! Every place is named by a short pattern of its bytes (`??`: any byte, for
//! what another build changes) that must be in the image's code exactly once,
//! never by an address. What a place gives (a function, a global a
//! displacement in it points at, a number in it) is read from the mapped
//! image. A pattern that matches zero times, or more than once, leaves that
//! site empty and the menu item that needs it says so, instead of guessing.
//! The patterns are for `game_scarlett_master.exe` 1.0.2.1 only; any other
//! build will fail to match, and the menu will say so.
//!
//! The script natives (teleport, world position, clearing the wanted level)
//! are found the same way mandy finds them: each native handler starts with
//! `cmp dword [rcx+10h], 0` and stores its own 64-bit hash in its error
//! block, so the scan reads the hash from every handler and takes the
//! function start from the `.pdata` unwind table. The hashes are
//! modpapi/scripthook-vi's native-database values (CC BY 4.0); the handler
//! shape and call context are kylepelham/El1xr's finding (GPL-3.0). The
//! natives used here are `PLAYER_PED_ID`, `GET_ENTITY_COORDS`,
//! `SET_ENTITY_COORDS` and `CLEAR_PLAYER_WANTED_LEVEL`.
//!
//! # What is deliberately not here
//!
//! No aimbot, triggerbot, ESP, wallhack, aim-assist or any targeting or
//! combat automation, at any depth. No god mode (`SET_ENTITY_INVINCIBLE`):
//! heal is the player action, and invincibility is not it. No spawn by model
//! name: that needs the shared spawn function and a MurmurHash3 of the model
//! name, which is a follow-up, not this menu. No `PlayerVehicle`: the health
//! cheat repairs the vehicle itself, so the menu does not need it. The nine
//! vehicle cheats are labelled `VEHICLE 1` to `VEHICLE 9` in table order:
//! which model each holds is the title's own and is not known until it is
//! tried in the game (eight distinct hashes across nine handlers; cheats 7
//! and 12 hold the same one).
//!
//! # Caveats, from mandy's runs
//!
//! Setting the time while the title is still loading crashed it (run d197):
//! set the time only once in the world. The update step may not run in menus
//! or cutscenes, so an action queued there waits until it does. The ped's
//! `+0x70` position is relative to the title's own origin, not world
//! coordinates: the menu's position line says so, and teleports use the
//! native's world coordinates. `WantedSet` is only ever called by the title
//! with the player's ped. Weather names are GTA V's nine in table order; only
//! `RAIN` and `THUNDER` are confirmed by the code, the rest are matched by
//! their name hash where the table carries it.
//!
//! # Sources
//!
//! - ProjectLeonida/mandy, `d3d12/crates/leonida-loader/src/game_actions.rs`
//!   (patterns, hook, cheat table), `d3d12/apps/leonida/src/game_actions.rs`
//!   (signatures, dispatch, natives), `d3d12/crates/leonida-loader/src/natives.rs`
//!   (native lookup), `docs/mod-menu.md` (method, cheat table, run receipts).
//! - tshadofr/Leila, patch 0017 (the mechanism's shape: one hooked call of
//!   the cheat input function, the deferred queue, the menu's own thread only
//!   queuing). The code here is written fresh; nothing of Leila's is copied.
//! - The hook itself is the tree's own `crate::callhook` (call-site redirect
//!   plus return interception), and the pattern scan walks the mapped image's
//!   own PE headers.

#[cfg(windows)]
use std::collections::VecDeque;
#[cfg(windows)]
use std::sync::Mutex;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// The switch. On only when the variable is exactly `"1"`.
pub const SWITCH: &str = "VICTORY_MOD_MENU";

/// Whether the menu is on: `VICTORY_MOD_MENU=1`, read once. This mirrors
/// `victory-gpu`'s `asked_for!` (`crates/victory-gpu/src/switch.rs`): on
/// only when the value is exactly `"1"`. The loader reads it here because it
/// cannot depend on `victory-gpu` — the dependency runs the other way, the
/// GPU menu depending on this loader module — so the two reads agree on the
/// same variable.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(SWITCH).is_some_and(|v| v == "1"))
}

/// The weather names the menu shows, in the order the title's table holds
/// them. GTA V's nine; only `RAIN` and `THUNDER` are confirmed by the code,
/// the rest are matched by their name hash where the table carries it.
pub const WEATHER_NAMES: [&str; 9] = [
    "EXTRASUNNY",
    "CLEAR",
    "CLOUDS",
    "OVERCAST",
    "FOGGY",
    "RAIN",
    "THUNDER",
    "SMOG",
    "WINDY",
];

/// Jenkins one-at-a-time hash, as the title hashes weather names (joaat).
/// Pure, so the menu can match the table's name hashes against the names
/// above without carrying a table of hashes.
pub fn joaat(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0;
    for &b in bytes {
        hash = hash.wrapping_add(u32::from(b));
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    hash
}

/// A byte pattern: `None` is `??` (any byte).
pub fn parse_pattern(hex: &str) -> Result<Vec<Option<u8>>, String> {
    let mut out = Vec::new();
    for token in hex.split_whitespace() {
        if token == "??" || token == "?" {
            out.push(None);
            continue;
        }
        let byte = u8::from_str_radix(token, 16)
            .map_err(|_| format!("pattern token {token:?} is not two hex digits or ??"))?;
        out.push(Some(byte));
    }
    if out.is_empty() {
        return Err("a pattern with no bytes matches everywhere".to_owned());
    }
    Ok(out)
}

/// Every offset in `haystack` where `needle` matches (`None` matches any
/// byte). Pure, and the scan the hook's table is built on.
pub fn scan_bytes(haystack: &[u8], needle: &[Option<u8>]) -> Vec<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return Vec::new();
    }
    // The first fixed byte is the anchor: `memchr` finds it fast, and the
    // full pattern is only checked there.
    let Some((first_at, first)) = needle
        .iter()
        .enumerate()
        .find_map(|(i, b)| b.map(|b| (i, b)))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = memchr::memchr(first, &haystack[from..]) {
        let at = from + at;
        let Some(start) = at.checked_sub(first_at) else {
            from = at + 1;
            continue;
        };
        if start + needle.len() > haystack.len() {
            break;
        }
        let matches = needle
            .iter()
            .enumerate()
            .all(|(i, b)| b.is_none_or(|b| haystack[start + i] == b));
        if matches {
            out.push(start);
        }
        from = at + 1;
    }
    out
}

/// The one offset in `haystack` where `needle` matches, or why there is not
/// exactly one: a pattern that matches zero times, or more than once, is not
/// a place.
pub fn find_unique(haystack: &[u8], needle: &[Option<u8>]) -> Result<usize, String> {
    match scan_bytes(haystack, needle).as_slice() {
        [] => Err("not found".to_owned()),
        [at] => Ok(*at),
        many => Err(format!("found {} times", many.len())),
    }
}

/// An action the menu asked for, run on the title's thread through its
/// deferred queue. The payload is eight `u32`s, so the queue can copy it
/// without knowing the action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// Run cheat `n` through the title's dispatcher (2 heal, 6 next weather,
    /// 7-15 the vehicle cheats).
    Cheat(u32),
    /// Set the wanted level to `level` (0-6), through `WantedSet`.
    Wanted(i32),
    /// Set the clock's hour, keeping its minute and second.
    ClockHour(i32),
    /// Freeze (`true`) or run (`false`) the clock, by its pause byte.
    ClockPause(bool),
    /// Force weather type `index` (`WeatherForce`).
    WeatherSet(u32),
    /// Release forced weather (`WeatherClear`).
    WeatherClear,
    /// Read the player's world position and keep it for the teleport.
    SavePosition,
    /// Move the player to the saved world position.
    TeleportSaved,
    /// Move the player `metres` ahead of where they face.
    JumpAhead(f32),
}

/// The discriminant each action is stored under in the payload.
const PAYLOAD_CHEAT: u32 = 1;
const PAYLOAD_WANTED: u32 = 2;
const PAYLOAD_CLOCK_HOUR: u32 = 3;
const PAYLOAD_CLOCK_PAUSE: u32 = 4;
const PAYLOAD_WEATHER_SET: u32 = 5;
const PAYLOAD_WEATHER_CLEAR: u32 = 6;
const PAYLOAD_SAVE_POSITION: u32 = 7;
const PAYLOAD_TELEPORT_SAVED: u32 = 8;
const PAYLOAD_JUMP_AHEAD: u32 = 9;

/// Eight `u32`s holding an action: the discriminant, then its arguments.
pub fn encode_action(action: Action) -> [u32; 8] {
    let mut payload = [0u32; 8];
    match action {
        Action::Cheat(n) => {
            payload[0] = PAYLOAD_CHEAT;
            payload[1] = n;
        }
        Action::Wanted(level) => {
            payload[0] = PAYLOAD_WANTED;
            payload[1] = level as u32;
        }
        Action::ClockHour(hour) => {
            payload[0] = PAYLOAD_CLOCK_HOUR;
            payload[1] = hour as u32;
        }
        Action::ClockPause(on) => {
            payload[0] = PAYLOAD_CLOCK_PAUSE;
            payload[1] = u32::from(on);
        }
        Action::WeatherSet(index) => {
            payload[0] = PAYLOAD_WEATHER_SET;
            payload[1] = index;
        }
        Action::WeatherClear => payload[0] = PAYLOAD_WEATHER_CLEAR,
        Action::SavePosition => payload[0] = PAYLOAD_SAVE_POSITION,
        Action::TeleportSaved => payload[0] = PAYLOAD_TELEPORT_SAVED,
        Action::JumpAhead(metres) => {
            payload[0] = PAYLOAD_JUMP_AHEAD;
            payload[1] = metres.to_bits();
        }
    }
    payload
}

/// The action a payload holds, or `None` for a discriminant this build does
/// not know (a queue entry from nowhere is left alone, not guessed at).
pub fn decode_action(payload: &[u32; 8]) -> Option<Action> {
    Some(match payload[0] {
        PAYLOAD_CHEAT => Action::Cheat(payload[1]),
        PAYLOAD_WANTED => Action::Wanted(payload[1] as i32),
        PAYLOAD_CLOCK_HOUR => Action::ClockHour(payload[1] as i32),
        PAYLOAD_CLOCK_PAUSE => Action::ClockPause(payload[1] != 0),
        PAYLOAD_WEATHER_SET => Action::WeatherSet(payload[1]),
        PAYLOAD_WEATHER_CLEAR => Action::WeatherClear,
        PAYLOAD_SAVE_POSITION => Action::SavePosition,
        PAYLOAD_TELEPORT_SAVED => Action::TeleportSaved,
        PAYLOAD_JUMP_AHEAD => Action::JumpAhead(f32::from_bits(payload[1])),
        _ => return None,
    })
}

// The mapped image, read through its own PE headers: the executable
// sections a pattern may match in, and the `.pdata` function starts the
// native lookup needs. Everything is bounds-checked against the image size;
// a header that does not parse is an error, not a guess.

#[cfg(windows)]
struct ImageView {
    base: usize,
    size: usize,
}

#[cfg(windows)]
impl ImageView {
    fn new(base: usize, size: usize) -> Self {
        ImageView { base, size }
    }

    /// The bytes at `rva`, or `None` past the image.
    fn bytes(&self, rva: usize, len: usize) -> Option<&[u8]> {
        let end = rva.checked_add(len)?;
        if end > self.size {
            return None;
        }
        // SAFETY: `rva..end` is inside the mapped image, which stays mapped
        // while the title runs (the loader holds it).
        Some(unsafe { std::slice::from_raw_parts((self.base + rva) as *const u8, len) })
    }

    fn read_u16(&self, rva: usize) -> Option<u16> {
        self.bytes(rva, 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&self, rva: usize) -> Option<u32> {
        self.bytes(rva, 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// The offset of the NT headers, or why the image is not a PE32+ image.
    fn nt_headers(&self) -> Result<usize, String> {
        if self.read_u16(0) != Some(0x5A4D) {
            return Err("the image does not start with MZ".to_owned());
        }
        let e_lfanew = self.read_u32(0x3C).ok_or("the image has no e_lfanew")? as usize;
        if self.read_u32(e_lfanew) != Some(0x0000_4550) {
            return Err("the image has no PE signature".to_owned());
        }
        Ok(e_lfanew)
    }

    /// The optional header's offset, and that it is a PE32+ image.
    fn optional_header(&self, nt: usize) -> Result<usize, String> {
        let opt = nt.checked_add(24).ok_or("the NT headers overflow")?;
        if self.read_u16(opt) != Some(0x20B) {
            return Err("the image is not PE32+".to_owned());
        }
        Ok(opt)
    }

    /// The executable sections: `(rva, length)` of each, in the image.
    /// A pattern is only ever matched in code, never in data.
    fn executable_sections(&self) -> Result<Vec<(usize, usize)>, String> {
        let nt = self.nt_headers()?;
        let opt = self.optional_header(nt)?;
        let sections = self
            .read_u16(nt + 6)
            .ok_or("the image has no section count")? as usize;
        let opt_size = self
            .read_u16(nt + 20)
            .ok_or("the image has no optional-header size")? as usize;
        let first = opt
            .checked_add(opt_size)
            .ok_or("the section table overflows")?;
        const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
        let mut out = Vec::new();
        for i in 0..sections {
            let at = first
                .checked_add(i * 40)
                .ok_or("the section table overflows")?;
            let characteristics = self
                .read_u32(at + 36)
                .ok_or("a section header is cut short")?;
            if characteristics & IMAGE_SCN_MEM_EXECUTE == 0 {
                continue;
            }
            let rva = self
                .read_u32(at + 12)
                .ok_or("a section header is cut short")? as usize;
            let mut len = self
                .read_u32(at + 8)
                .ok_or("a section header is cut short")? as usize;
            if len == 0 {
                len = self
                    .read_u32(at + 16)
                    .ok_or("a section header is cut short")? as usize;
            }
            if rva >= self.size || len == 0 {
                continue;
            }
            out.push((rva, len.min(self.size - rva)));
        }
        if out.is_empty() {
            return Err("the image has no executable section".to_owned());
        }
        Ok(out)
    }

    /// The `.pdata` function ranges (start, end) as RVAs, sorted by start:
    /// the unwind table's `RUNTIME_FUNCTION` entries. A native handler's
    /// start is the nearest range starting at or before its check, within
    /// 0x20 bytes.
    fn exception_ranges(&self) -> Result<Vec<(u32, u32)>, String> {
        let nt = self.nt_headers()?;
        let opt = self.optional_header(nt)?;
        let dirs = opt.checked_add(112).ok_or("the data directory overflows")?;
        let count = self
            .read_u32(opt + 108)
            .ok_or("the image has no directory count")?;
        if count <= 3 {
            return Err("the image has no exception directory".to_owned());
        }
        let va = self
            .read_u32(dirs + 3 * 8)
            .ok_or("the exception directory is cut short")? as usize;
        let size = self
            .read_u32(dirs + 3 * 8 + 4)
            .ok_or("the exception directory is cut short")? as usize;
        if va == 0 || size < 12 {
            return Err("the image has no exception directory".to_owned());
        }
        let entries = self
            .bytes(va, size)
            .ok_or("the exception directory is past the image")?;
        let mut ranges: Vec<(u32, u32)> = entries
            .chunks_exact(12)
            .filter_map(|e| {
                let start = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
                let end = u32::from_le_bytes([e[4], e[5], e[6], e[7]]);
                (end > start).then_some((start, end))
            })
            .collect();
        ranges.sort_unstable();
        ranges.dedup();
        if ranges.is_empty() {
            return Err("the exception directory is empty".to_owned());
        }
        Ok(ranges)
    }
}

/// The target of a `call rel32` at `at`: the instruction after it, plus the
/// displacement. Read from the image, never assumed.
#[cfg(windows)]
fn rel32_target(view: &ImageView, at: usize) -> Result<usize, String> {
    let rel = view
        .read_u32(at + 1)
        .ok_or("a call's displacement is past the image")? as i32;
    let next = at.checked_add(5).ok_or("a call overflows")?;
    let target = (next as i64)
        .checked_add(i64::from(rel))
        .ok_or("a call's target overflows")?;
    if target < view.base as i64 || target as usize >= view.base + view.size {
        return Err("a call's target is outside the image".to_owned());
    }
    Ok(target as usize)
}

/// The target of a RIP-relative displacement at `disp_at`, whose instruction
/// ends at `next`: `next` plus the displacement.
#[cfg(windows)]
fn rip_target(view: &ImageView, disp_at: usize, next: usize) -> Result<usize, String> {
    let disp = view
        .read_u32(disp_at)
        .ok_or("a displacement is past the image")? as i32;
    let target = (next as i64)
        .checked_add(i64::from(disp))
        .ok_or("a displacement's target overflows")?;
    if target < view.base as i64 || target as usize >= view.base + view.size {
        return Err("a displacement's target is outside the image".to_owned());
    }
    Ok(target as usize)
}

/// A `u32` read from the image at `at`.
#[cfg(windows)]
fn read_u32_at(view: &ImageView, at: usize) -> Result<u32, String> {
    let rva = at
        .checked_sub(view.base)
        .ok_or("an address is below the image")?;
    view.read_u32(rva)
        .ok_or("a number is past the image".to_owned())
}

/// A `u64` read from the image at `at`.
#[cfg(windows)]
fn read_u64_at(view: &ImageView, at: usize) -> Result<u64, String> {
    let rva = at
        .checked_sub(view.base)
        .ok_or("an address is below the image")?;
    let bytes = view
        .bytes(rva, 8)
        .ok_or("a number is past the image".to_owned())?;
    Ok(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

/// Every place the menu needs, as absolute addresses in the mapped image.
/// `None` is not used: `resolve` either fills them all or fails with the
/// name of the pattern that did not resolve.
#[cfg(windows)]
struct Places {
    /// The `call` of the cheat input function, whose rel32 the hook rewrites.
    hook_call: usize,
    /// The cheat input function itself.
    cheats_update: usize,
    /// The deferred-queue submit function (queue 4).
    defer: usize,
    /// The cheat dispatcher: a pointer to the cheat number.
    cheat_dispatch: usize,
    /// The cheat table (16 entries), checked to lie in the image.
    cheat_table: usize,
    /// The global holding the player ped pointer.
    player_ped: usize,
    /// `WantedSet(ped, level, flag, 1, 1)`.
    wanted_set: usize,
    /// `WantedGet(entity_id)`: the wanted state, or null.
    wanted_get: usize,
    /// The wanted level's offset in that state.
    wanted_level_at: u32,
    /// `ClockSet(hour, minute, second)`.
    clock_set: usize,
    /// The clock global: hour, minute, second, millisecond.
    clock_time: usize,
    /// The clock pause byte.
    clock_paused: usize,
    /// `WeatherForce(index, 0)`.
    weather_force: usize,
    /// The weather global: its first `u32` is the type count.
    weather: usize,
    /// `WeatherClear()`: forced weather to -1.
    weather_clear: usize,
    /// The global holding the forced weather index (-1 when none).
    weather_forced: usize,
    /// The weather types table: entries of 0x38 bytes, name hash first.
    weather_types: usize,
}

/// The patterns, in mandy's order (ProjectLeonida/mandy,
/// `d3d12/crates/leonida-loader/src/game_actions.rs`). Each must occur
/// exactly once in the image's code; what it yields is derived in
/// `resolve` from the bytes around the match, never from a fixed address.
#[cfg(windows)]
const PATTERNS: &[(&str, &str)] = &[
    (
        "cheats_update",
        "48 83 EC 28 E8 07 00 00 00 B0 01 48 83 C4 28 C3 56 57 53 48 83 EC 30 8B 35",
    ),
    (
        "defer",
        "B9 04 00 00 00 4C 8D 0D ?? ?? ?? ?? C6 05 ?? ?? ?? ?? 01 48 89 02 4C 89 42 08 4C 8D 05 ?? ?? ?? ?? 4C 89 4A 10 C7 00 00 00 00 00 4C 89 42 18 E8 ?? ?? ?? ??",
    ),
    (
        "cheat_dispatch",
        "8B 01 48 8D 48 F0 48 83 F9 03 73 0C 48 8D 0D ?? ?? ?? ?? 80 34 08 01 C3 48 8D 0D ?? ?? ?? ?? 48 FF 24 C1",
    ),
    (
        "player_ped",
        "48 83 EC 38 48 8B 05 ?? ?? ?? ?? 48 89 CA 48 85 C0 74 1B C5 F8 28 40 70",
    ),
    (
        "wanted_set",
        "8B 9E 9C 00 00 00 40 8A AC 24 ?? ?? ?? ?? 89 D7 45 89 C7 45 89 CD 89 D9 E8 ?? ?? ?? ?? 48 85 C0 0F 84 ?? ?? ?? ?? 44 8B A0 ?? ?? 00 00",
    ),
    (
        "clock_set",
        "56 57 53 48 83 EC 50 C5 FC 10 05 ?? ?? ?? ?? 45 89 C1 41 89 D0 89 CA 48 8D 74 24 30 48 8D 0D ?? ?? ?? ?? 48 8D 3D",
    ),
    (
        "clock_paused",
        "80 3D ?? ?? ?? ?? 00 8B 05 ?? ?? ?? ?? 75 ?? C5 FA 10 05 ?? ?? ?? ?? C5 F0 57 C9 31 C9 C5 FA 59",
    ),
    (
        "weather_force",
        "56 57 48 83 EC 28 39 0D ?? ?? ?? ?? 76 ?? 89 D6 89 CF E8 ?? ?? ?? ?? 89 F2 89 F9 C7 05 ?? ?? ?? ?? 00 00 00 00 83 E2 02 D1 EA E8 ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? 89 3D ?? ?? ?? ?? 89 3D ?? ?? ?? ?? 89 3D ?? ?? ?? ??",
    ),
    (
        "weather_clear",
        "48 83 EC 28 C5 F0 57 C9 B9 FF FF FF FF 41 B0 01 C7 05 ?? ?? ?? ?? FF FF FF FF E8",
    ),
    (
        "weather_types",
        "48 8B 0D ?? ?? ?? ?? 48 8D 54 24 ?? 66 41 B8 00 80 C5 F8 2E 05 ?? ?? ?? ?? 0F 97 C0 48 81 C6 ?? ?? ?? ?? 8B 84 87 ?? ?? 00 00 48 6B C0 38 8B 04 01",
    ),
];

/// The single match of `pattern` across the image's executable sections, as
/// an absolute address, or why there is not exactly one.
#[cfg(windows)]
fn find_pattern(
    view: &ImageView,
    sections: &[(usize, usize)],
    pattern: &[Option<u8>],
) -> Result<usize, String> {
    let mut found: Vec<usize> = Vec::new();
    for &(rva, len) in sections {
        let Some(bytes) = view.bytes(rva, len) else {
            continue;
        };
        for at in scan_bytes(bytes, pattern) {
            found.push(view.base + rva + at);
        }
    }
    match found.as_slice() {
        [] => Err("not found".to_owned()),
        [at] => Ok(*at),
        many => Err(format!("found {} times", many.len())),
    }
}

/// Every place, resolved from the mapped image, or the name of the pattern
/// that did not resolve and why. Nothing here is a fixed address.
#[cfg(windows)]
fn resolve(view: &ImageView) -> Result<Places, String> {
    let sections = view.executable_sections()?;
    let mut at: [usize; PATTERNS.len()] = [0; PATTERNS.len()];
    for (i, (name, hex)) in PATTERNS.iter().enumerate() {
        let pattern = parse_pattern(hex).map_err(|why| format!("{name}: {why}"))?;
        at[i] = find_pattern(view, &sections, &pattern).map_err(|why| format!("{name}: {why}"))?;
    }
    let [
        cheats_update_at,
        defer_at,
        cheat_dispatch_at,
        player_ped_at,
        wanted_set_at,
        clock_set_at,
        clock_paused_at,
        weather_force_at,
        weather_clear_at,
        weather_types_at,
    ] = at;
    // `cheats_update`: the call at +4 targets the function at +16.
    let hook_call = cheats_update_at + 4;
    let cheats_update =
        rel32_target(view, hook_call).map_err(|why| format!("cheats_update: {why}"))?;
    // `defer`: the `call` at the pattern's end.
    let defer = rel32_target(view, defer_at + 47).map_err(|why| format!("defer: {why}"))?;
    // `cheat_dispatch`: the function starts the pattern; the table is the
    // second `lea` in it.
    let cheat_table = rip_target(view, cheat_dispatch_at + 27, cheat_dispatch_at + 31)
        .map_err(|why| format!("cheat_dispatch: {why}"))?;
    // The table's sixteen entries must be code in the image, or the pattern
    // matched the wrong place.
    for i in 0..16usize {
        let entry = read_u64_at(view, cheat_table + i * 8)
            .map_err(|why| format!("cheat_dispatch: {why}"))?;
        if entry < view.base as u64 || entry >= (view.base + view.size) as u64 {
            return Err("cheat_dispatch: a table entry points outside the image".to_owned());
        }
    }
    // `player_ped`: the global the `mov rax, [rip+..]` at +4 loads.
    let player_ped = rip_target(view, player_ped_at + 7, player_ped_at + 11)
        .map_err(|why| format!("player_ped: {why}"))?;
    // `wanted_set`: the function starts 39 bytes before the pattern, and
    // must be 16-aligned; the level offset is the number at +41; the
    // `WantedGet` is the call at +25.
    let Some(wanted_set) = wanted_set_at.checked_sub(39) else {
        return Err("wanted_set: the pattern is too near the image start".to_owned());
    };
    if wanted_set % 16 != 0 {
        return Err("wanted_set: the function start is not 16-aligned".to_owned());
    }
    let wanted_get =
        rel32_target(view, wanted_set_at + 25).map_err(|why| format!("wanted_set: {why}"))?;
    let wanted_level_at =
        read_u32_at(view, wanted_set_at + 41).map_err(|why| format!("wanted_set: {why}"))?;
    // `clock_set`: the function starts the pattern; the clock global is the
    // `lea rcx, [rip+..]` at +28.
    let clock_time = rip_target(view, clock_set_at + 31, clock_set_at + 35)
        .map_err(|why| format!("clock_set: {why}"))?;
    // `clock_paused`: the byte the `cmp byte [rip+..], 0` at the pattern's
    // start reads.
    let clock_paused = rip_target(view, clock_paused_at + 2, clock_paused_at + 7)
        .map_err(|why| format!("clock_paused: {why}"))?;
    // `weather_force`: the function starts the pattern; the weather global
    // is the `cmp ecx, [rip+..]` at +6.
    let weather = rip_target(view, weather_force_at + 8, weather_force_at + 12)
        .map_err(|why| format!("weather_force: {why}"))?;
    // `weather_clear`: the function starts the pattern; the forced index is
    // the `mov dword [rip+..], -1` at +16.
    let weather_forced = rip_target(view, weather_clear_at + 18, weather_clear_at + 22)
        .map_err(|why| format!("weather_clear: {why}"))?;
    // `weather_types`: the table the `mov rcx, [rip+..]` at the pattern's
    // start loads.
    let weather_types = rip_target(view, weather_types_at + 3, weather_types_at + 7)
        .map_err(|why| format!("weather_types: {why}"))?;
    Ok(Places {
        hook_call,
        cheats_update,
        defer,
        cheat_dispatch: cheat_dispatch_at,
        cheat_table,
        player_ped,
        wanted_set,
        wanted_get,
        wanted_level_at,
        clock_set: clock_set_at,
        clock_time,
        clock_paused,
        weather_force: weather_force_at,
        weather,
        weather_clear: weather_clear_at,
        weather_forced,
        weather_types,
    })
}

// The script natives, found by hash: each native handler starts with
// `cmp dword [rcx+10h], 0` and stores its own 64-bit hash in its error
// block, so the scan reads the hash from every handler and takes the
// function start from the `.pdata` unwind table. The hashes are
// modpapi/scripthook-vi's native-database values; the handler shape and
// call context are kylepelham/El1xr's finding (see the module doc).

/// `PLAYER_PED_ID`: no arguments, a two-slot ped reference.
#[cfg(windows)]
const NATIVE_PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
/// `GET_ENTITY_COORDS`: the player's world position.
#[cfg(windows)]
const NATIVE_GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
/// `SET_ENTITY_COORDS`: move the player to world coordinates.
#[cfg(windows)]
const NATIVE_SET_ENTITY_COORDS: u64 = 0xF9F5_FD94_F97B_C258;
/// `CLEAR_PLAYER_WANTED_LEVEL`: clear the wanted level (the HUD stars, which
/// `WantedSet` alone leaves behind).
#[cfg(windows)]
const NATIVE_CLEAR_PLAYER_WANTED_LEVEL: u64 = 0x6D73_8559_B1B4_6693;

/// The check every native handler starts with: `cmp dword [rcx+10h], 0`.
#[cfg(windows)]
const NATIVE_HANDLER_CHECK: [u8; 4] = [0x83, 0x79, 0x10, 0x00];

/// The natives the menu uses, as handler addresses. A missing one leaves
/// its menu items off with a message; it never fails the menu.
#[cfg(windows)]
#[derive(Default)]
struct Natives {
    player_ped_id: Option<usize>,
    get_entity_coords: Option<usize>,
    set_entity_coords: Option<usize>,
    clear_player_wanted_level: Option<usize>,
}

#[cfg(windows)]
impl Natives {
    /// How many of the four were found, for the start summary.
    fn found(&self) -> usize {
        [
            self.player_ped_id,
            self.get_entity_coords,
            self.set_entity_coords,
            self.clear_player_wanted_level,
        ]
        .iter()
        .filter(|n| n.is_some())
        .count()
    }
}

/// Whether `needle` occurs in `haystack`.
#[cfg(windows)]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// The natives, found by hash. Each handler's start is the nearest `.pdata`
/// range starting at or before its check, within 0x20 bytes; a hash found at
/// two handlers names neither (mandy's rule).
#[cfg(windows)]
fn find_natives(view: &ImageView) -> Natives {
    let Ok(sections) = view.executable_sections() else {
        return Natives::default();
    };
    let Ok(ranges) = view.exception_ranges() else {
        return Natives::default();
    };
    // The handler checks, as absolute addresses.
    let mut checks: Vec<usize> = Vec::new();
    for &(rva, len) in &sections {
        let Some(bytes) = view.bytes(rva, len) else {
            continue;
        };
        let pattern: Vec<Option<u8>> = NATIVE_HANDLER_CHECK.iter().map(|b| Some(*b)).collect();
        for at in scan_bytes(bytes, &pattern) {
            checks.push(view.base + rva + at);
        }
    }
    // The candidate handlers: one range per check, the nearest start at or
    // before it.
    let mut handlers: Vec<(usize, usize)> = Vec::new();
    for check in checks {
        let check_rva = check - view.base;
        let Some(&(start, end)) = ranges
            .iter()
            .filter(|(start, _)| {
                *start as usize <= check_rva && check_rva - *start as usize <= 0x20
            })
            .max_by_key(|(start, _)| *start)
        else {
            continue;
        };
        let pair = (view.base + start as usize, view.base + end as usize);
        if !handlers.contains(&pair) {
            handlers.push(pair);
        }
    }
    let wanted: [u64; 4] = [
        NATIVE_PLAYER_PED_ID,
        NATIVE_GET_ENTITY_COORDS,
        NATIVE_SET_ENTITY_COORDS,
        NATIVE_CLEAR_PLAYER_WANTED_LEVEL,
    ];
    let mut found: [Option<usize>; 4] = [None; 4];
    let mut counts = [0usize; 4];
    for (start, end) in handlers {
        if end <= start || end - start > view.size {
            continue;
        }
        let Some(bytes) = view.bytes(start - view.base, end - start) else {
            continue;
        };
        for (i, hash) in wanted.iter().enumerate() {
            if contains_bytes(bytes, &hash.to_le_bytes()) {
                counts[i] += 1;
                if counts[i] == 1 {
                    found[i] = Some(start);
                }
            }
        }
    }
    // A hash at two handlers names neither: keep only the hashes seen
    // exactly once.
    let mut out = Natives::default();
    let slots = [
        &mut out.player_ped_id,
        &mut out.get_entity_coords,
        &mut out.set_entity_coords,
        &mut out.clear_player_wanted_level,
    ];
    for (i, slot) in slots.into_iter().enumerate() {
        if counts[i] == 1 {
            *slot = found[i];
        }
    }
    out
}

/// A native call's context: the argument slots, the result slots, their
/// count, and scratch. Arguments and results are 8-byte slots (a vector is
/// four packed floats in two slots).
#[cfg(windows)]
#[repr(C)]
struct CallContext {
    args: *mut u64,
    ret: *mut u64,
    count: i32,
    rest: [u32; 23],
}

/// A native handler: the function a hash names.
#[cfg(windows)]
type NativeHandler = unsafe extern "C" fn(*mut CallContext);

/// Calls a native handler with `args` slots, writing the result into `ret`.
/// The slots live on our stack for the call.
#[cfg(windows)]
unsafe fn call_native(handler: usize, args: &[u64], ret: &mut [u64]) {
    let mut ctx = CallContext {
        args: args.as_ptr() as *mut u64,
        ret: ret.as_mut_ptr(),
        count: args.len() as i32,
        rest: [0; 23],
    };
    let f: NativeHandler = unsafe {
        // SAFETY: the handler address came from the native scan (a `.pdata`
        // function start holding the hash), and `NativeHandler` is the
        // handler's shape: one pointer argument, the call context.
        std::mem::transmute(handler)
    };
    // SAFETY: the handler was found by hash, the context's slots are ours
    // for the call, and `count` is the number of argument slots.
    unsafe { f(&mut ctx) };
}

// The install, the hook, the queue, and the actions. Everything here is
// Windows-only: it touches the title's code and memory.

// The game's own function shapes. `extern "C"` is the win64 ABI on this
// target (x86_64-pc-windows-msvc), as mandy documents them.

/// The cheat dispatcher: a pointer to the cheat number.
#[cfg(windows)]
type CheatDispatch = unsafe extern "C" fn(*const u32);
/// `WantedSet`: the player's ped, the level (0-6), and three flags.
#[cfg(windows)]
type WantedSet = unsafe extern "C" fn(usize, i32, u32, u32, u32);
/// `WantedGet`: the entity id, the wanted state (or null).
#[cfg(windows)]
type WantedGet = unsafe extern "C" fn(u32) -> usize;
/// `ClockSet`: the hour, minute and second.
#[cfg(windows)]
type ClockSet = unsafe extern "C" fn(i32, i32, i32);
/// `WeatherForce`: the weather type index and its flags.
#[cfg(windows)]
type WeatherForce = unsafe extern "C" fn(u32, u32);
/// `WeatherClear`: release the forced weather.
#[cfg(windows)]
type WeatherClear = unsafe extern "C" fn();
/// `Defer`: the queue (4, the cheat queue) and the closure.
#[cfg(windows)]
type Defer = unsafe extern "C" fn(u32, *const Closure);

/// A deferred call's closure: the payload, and the three functions the queue
/// uses to run it, copy it and drop it.
#[cfg(windows)]
#[repr(C)]
struct Closure {
    data: *mut u32,
    call: unsafe extern "C" fn(*mut u32),
    copy: unsafe extern "C" fn(*mut u32, *const u32),
    drop: unsafe extern "C" fn(*mut u32),
}

/// The places and natives, once installed. The hook and the queue read them
/// from any thread; they are written once, by `start`, before the title runs.
#[cfg(windows)]
static PLACES: std::sync::OnceLock<Places> = std::sync::OnceLock::new();
#[cfg(windows)]
static NATIVES: std::sync::OnceLock<Natives> = std::sync::OnceLock::new();
/// Whether the hook is in.
#[cfg(windows)]
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// How the install went, for the menu to show when it did not happen.
#[cfg(windows)]
static INSTALL_NOTE: Mutex<String> = Mutex::new(String::new());
/// The actions the menu asked for, waiting for the title's thread.
#[cfg(windows)]
static QUEUE: Mutex<VecDeque<Action>> = Mutex::new(VecDeque::new());
/// What the last action the title ran did.
#[cfg(windows)]
static LAST: Mutex<String> = Mutex::new(String::new());
/// Whether never-wanted is on (a flag only; the poll does the clearing).
#[cfg(windows)]
static NEVER_WANTED: AtomicBool = AtomicBool::new(false);
/// The wanted level as last read on the title's thread; `u32::MAX` is "not
/// read yet".
#[cfg(windows)]
static LAST_WANTED: AtomicU32 = AtomicU32::new(u32::MAX);
/// The saved position, for the teleport.
#[cfg(windows)]
static SAVED_POS: Mutex<Option<(f32, f32, f32)>> = Mutex::new(None);
/// The address of the return stub, made by `start` before the hook.
#[cfg(windows)]
static AFTER_STUB: AtomicUsize = AtomicUsize::new(0);

/// The payload ring: 256 slots, round-robin, never freed. The queue runs a
/// closure within a frame or two of submission, and the menu queues at most
/// one action per keypress, so a slot is reused only after 256 submissions —
/// long after the earlier action ran. The `copy` callback duplicates the
/// payload into the queue's storage, so a ring slot only has to live until
/// the queue takes its copy.
#[cfg(windows)]
static PAYLOAD_RING: Mutex<([[u32; 8]; 256], usize)> = Mutex::new(([[0; 8]; 256], 0));

/// Puts a payload in the next ring slot and returns its address. The address
/// is stable (the ring is a `static`); the lock only serialises which slot is
/// next.
#[cfg(windows)]
fn alloc_payload(payload: [u32; 8]) -> *mut u32 {
    let mut ring = PAYLOAD_RING.lock().unwrap_or_else(|e| e.into_inner());
    let (slots, next) = &mut *ring;
    let slot = *next;
    slots[slot] = payload;
    *next = (*next + 1) % 256;
    slots[slot].as_mut_ptr()
}

/// A value read from the title's memory, unaligned-safe. The caller vouches
/// for the address: a pattern-derived global (in the image, checked by
/// `resolve`) or a field of the player ped (null-checked, the title's own).
#[cfg(windows)]
unsafe fn read_mem<T: Copy>(at: usize) -> T {
    // SAFETY: the caller's address.
    unsafe { std::ptr::read_unaligned(at as *const T) }
}

/// The player's ped, or `None` before the player exists. The global holds the
/// ped the title maintains; a null is "no player yet".
#[cfg(windows)]
fn read_player_ped(places: &Places) -> Option<usize> {
    // SAFETY: `player_ped` is a pattern-derived global, in the image; the
    // read is one aligned pointer load, and a null means no player.
    let ped: usize = unsafe { read_mem(places.player_ped) };
    if ped == 0 { None } else { Some(ped) }
}

/// The wanted level now, or `None` before the player exists or the state is
/// not found. Reads the entity id from the ped, then the level from the
/// wanted state.
#[cfg(windows)]
fn wanted_level_now(places: &Places) -> Option<u32> {
    let ped = read_player_ped(places)?;
    // SAFETY: the entity id is a `u32` field of the player ped, at the
    // offset mandy gives (0x9C), read unaligned-safe.
    let entity_id: u32 = unsafe { read_mem(ped + 0x9C) };
    let get: WantedGet = unsafe {
        // SAFETY: `WantedGet`, found by pattern; its shape is (entity id)
        // returning the wanted state.
        std::mem::transmute(places.wanted_get)
    };
    // SAFETY: the entity id is the player's, the call runs on the title's
    // thread, and a null return means "no state".
    let state = unsafe { get(entity_id) };
    if state == 0 {
        return None;
    }
    // SAFETY: the level is a `u32` field of the wanted state, at the offset
    // the pattern gave, read unaligned-safe.
    let level: u32 = unsafe { read_mem(state + places.wanted_level_at as usize) };
    Some(level)
}

/// The player's ped as a native reference (two slots), or `None` if the
/// native is missing.
#[cfg(windows)]
fn ped_ref(natives: Option<&Natives>) -> Option<(u64, u64)> {
    let handler = natives?.player_ped_id?;
    let mut ret = [0u64; 4];
    // SAFETY: the handler was found by hash; it takes no arguments and
    // writes the reference into our slots.
    unsafe { call_native(handler, &[], &mut ret) };
    Some((ret[0], ret[1]))
}

/// The player's world position from the native, or `None` if the native is
/// missing. Four floats come back in two slots: x and y in the first, z in
/// the second.
#[cfg(windows)]
fn world_position(natives: Option<&Natives>) -> Option<(f32, f32, f32)> {
    let handler = natives?.get_entity_coords?;
    let (r0, r1) = ped_ref(natives)?;
    let mut ret = [0u64; 4];
    // SAFETY: the handler was found by hash; the reference and the `1` are
    // its arguments, and the position comes back in our slots.
    unsafe { call_native(handler, &[r0, r1, 1], &mut ret) };
    let x = f32::from_bits(ret[0] as u32);
    let y = f32::from_bits((ret[0] >> 32) as u32);
    let z = f32::from_bits(ret[1] as u32);
    Some((x, y, z))
}

/// The player's forward direction, from the ped's matrix (`+0x50`), or
/// `None` before the player exists.
#[cfg(windows)]
fn forward(places: &Places) -> Option<(f32, f32, f32)> {
    let ped = read_player_ped(places)?;
    // SAFETY: the forward vector is three floats in the ped's matrix, at the
    // offset mandy gives (+0x50), read unaligned-safe.
    let x: f32 = unsafe { read_mem(ped + 0x50) };
    let y: f32 = unsafe { read_mem(ped + 0x54) };
    let z: f32 = unsafe { read_mem(ped + 0x58) };
    Some((x, y, z))
}

/// Runs an action through the title's own functions, on the title's thread,
/// and says what it did. Called by the queue's `call`, never by the menu.
#[cfg(windows)]
unsafe fn perform(action: Action) -> String {
    let Some(places) = PLACES.get() else {
        return "MENU NOT INSTALLED".to_owned();
    };
    let natives = NATIVES.get();
    match action {
        Action::Cheat(n) => {
            let dispatch: CheatDispatch = unsafe {
                // SAFETY: the dispatcher, found by pattern; its shape is a
                // pointer to the cheat number.
                std::mem::transmute(places.cheat_dispatch)
            };
            // SAFETY: the dispatcher is the title's own cheat entry; `n` is
            // a `u32` on our stack, and the call runs on the title's thread.
            unsafe { dispatch(&n) };
            format!("CHEAT {n} RUN")
        }
        Action::Wanted(level) => {
            let level = level.clamp(0, 6);
            let Some(ped) = read_player_ped(places) else {
                return "NO PLAYER YET".to_owned();
            };
            let now = wanted_level_now(places);
            let lowering = now.map_or(level == 0, |n| (level as u32) < n);
            let set: WantedSet = unsafe {
                // SAFETY: `WantedSet`, found by pattern; (ped, level, flags).
                std::mem::transmute(places.wanted_set)
            };
            // SAFETY: the ped is the player's, the level is clamped 0-6,
            // and the call runs on the title's thread.
            unsafe { set(ped, level, u32::from(lowering), 1, 1) };
            if level == 0 {
                // The HUD keeps its stars unless the clear native runs too.
                if let Some(clear) = natives.and_then(|n| n.clear_player_wanted_level) {
                    if let Some((r0, r1)) = ped_ref(natives) {
                        let mut ret = [0u64; 4];
                        // SAFETY: the clear native, found by hash; the ped
                        // reference is its argument, the slots ours.
                        unsafe { call_native(clear, &[r0, r1], &mut ret) };
                    }
                }
                return "WANTED 0 (CLEARED)".to_owned();
            }
            format!("WANTED {level}")
        }
        Action::ClockHour(hour) => {
            let Some((_, minute, second)) = clock_time() else {
                return "CLOCK NOT FOUND".to_owned();
            };
            let set: ClockSet = unsafe {
                // SAFETY: `ClockSet`, found by pattern; (hour, minute, second).
                std::mem::transmute(places.clock_set)
            };
            // SAFETY: the hour is 0-23, the minutes and seconds are the
            // title's own, and the call runs on the title's thread.
            unsafe { set(hour, minute, second) };
            format!("TIME {hour:02}:{minute:02}")
        }
        Action::ClockPause(on) => {
            // SAFETY: `clock_paused` is a pattern-derived global, in the
            // image; the byte is the title's own pause flag.
            unsafe { std::ptr::write_unaligned(places.clock_paused as *mut u8, u8::from(on)) };
            if on {
                "TIME FROZEN".to_owned()
            } else {
                "TIME RUNNING".to_owned()
            }
        }
        Action::WeatherSet(index) => {
            let force: WeatherForce = unsafe {
                // SAFETY: `WeatherForce`, found by pattern; (type index, flags).
                std::mem::transmute(places.weather_force)
            };
            // SAFETY: the index is the title's own weather type, the flags
            // are 0 as mandy calls it, and the call runs on the title's thread.
            unsafe { force(index, 0) };
            let name = weather_name(index).unwrap_or("?");
            format!("WEATHER {name}")
        }
        Action::WeatherClear => {
            let clear: WeatherClear = unsafe {
                // SAFETY: `WeatherClear`, found by pattern; no arguments.
                std::mem::transmute(places.weather_clear)
            };
            // SAFETY: the call runs on the title's thread.
            unsafe { clear() };
            "WEATHER RELEASED".to_owned()
        }
        Action::SavePosition => {
            let Some((x, y, z)) = world_position(natives) else {
                return "POSITION NOT FOUND".to_owned();
            };
            *SAVED_POS.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y, z));
            format!("POSITION SAVED ({x:.0}, {y:.0}, {z:.0})")
        }
        Action::TeleportSaved => {
            let Some((x, y, z)) = *SAVED_POS.lock().unwrap_or_else(|e| e.into_inner()) else {
                return "NO SAVED POSITION".to_owned();
            };
            let Some(handler) = natives.and_then(|n| n.set_entity_coords) else {
                return "TELEPORT NOT FOUND".to_owned();
            };
            let Some((r0, r1)) = ped_ref(natives) else {
                return "NO PLAYER YET".to_owned();
            };
            let args = [
                r0,
                r1,
                (f32::to_bits(x) as u64) | ((f32::to_bits(y) as u64) << 32),
                f32::to_bits(z) as u64,
                0,
                0,
                0,
                1,
                0,
            ];
            let mut ret = [0u64; 4];
            // SAFETY: the handler was found by hash; the arguments are the
            // ped reference and the packed coordinates, the slots ours.
            unsafe { call_native(handler, &args, &mut ret) };
            "TELEPORTED".to_owned()
        }
        Action::JumpAhead(metres) => {
            let Some((x, y, z)) = world_position(natives) else {
                return "POSITION NOT FOUND".to_owned();
            };
            let Some((fx, fy, fz)) = forward(places) else {
                return "NO PLAYER YET".to_owned();
            };
            let Some(handler) = natives.and_then(|n| n.set_entity_coords) else {
                return "TELEPORT NOT FOUND".to_owned();
            };
            let Some((r0, r1)) = ped_ref(natives) else {
                return "NO PLAYER YET".to_owned();
            };
            let (tx, ty, tz) = (x + fx * metres, y + fy * metres, z + fz * metres);
            let args = [
                r0,
                r1,
                (f32::to_bits(tx) as u64) | ((f32::to_bits(ty) as u64) << 32),
                f32::to_bits(tz) as u64,
                0,
                0,
                0,
                1,
                0,
            ];
            let mut ret = [0u64; 4];
            // SAFETY: as for `TeleportSaved`.
            unsafe { call_native(handler, &args, &mut ret) };
            format!("JUMPED {metres:.0}M")
        }
    }
}

/// The queue's call: runs the action and records what it did.
#[cfg(windows)]
unsafe extern "C" fn closure_call(data: *mut u32) {
    // SAFETY: the queue passes the payload it copied from our ring slot:
    // eight `u32`s.
    let payload: [u32; 8] = unsafe { std::ptr::read_unaligned(data as *const [u32; 8]) };
    let Some(action) = decode_action(&payload) else {
        return;
    };
    // SAFETY: the action runs on the title's thread, through the title's own
    // functions, as the queue requires.
    let message = unsafe { perform(action) };
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = message;
}

/// The queue's copy: duplicates the payload into the queue's own storage.
/// The payload is plain values, so the copy is a plain copy.
#[cfg(windows)]
unsafe extern "C" fn closure_copy(dst: *mut u32, src: *const u32) {
    // SAFETY: the queue passes two payload buffers of eight `u32`s.
    unsafe { std::ptr::copy_nonoverlapping(src, dst, 8) };
}

/// The queue's drop: nothing to free. The payloads are plain values in a
/// static ring, and any copy the queue made is the queue's own storage.
#[cfg(windows)]
unsafe extern "C" fn closure_drop(_data: *mut u32) {}

/// Hands an action to the title's deferred queue (queue 4, the cheat queue).
/// The queue copies the closure and runs it on the title's thread. Called
/// only from `drain_queue`, on the title's thread, with validated places.
#[cfg(windows)]
fn submit(places: &Places, action: Action) {
    let payload = encode_action(action);
    let data = alloc_payload(payload);
    let closure = Closure {
        data,
        call: closure_call,
        copy: closure_copy,
        drop: closure_drop,
    };
    let defer: Defer = unsafe {
        // SAFETY: `defer` is the title's deferred-call function, found by
        // pattern; its shape is (queue, closure).
        std::mem::transmute(places.defer)
    };
    // SAFETY: the closure's payload lives in the static ring, its callbacks
    // are ours, queue 4 is the title's cheat queue, and the call runs on the
    // title's thread.
    unsafe { defer(4, &closure) };
}

/// Hands every queued action to the title's deferred queue. Runs in the
/// `After` routine, on the title's thread.
#[cfg(windows)]
fn drain_queue() {
    let Some(places) = PLACES.get() else {
        return;
    };
    let actions: Vec<Action> = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if queue.is_empty() {
            return;
        }
        queue.drain(..).collect()
    };
    for action in actions {
        submit(places, action);
    }
}

/// Refreshes the cached wanted level, and clears it again if never-wanted is
/// on. Runs in the `After` routine, on the title's thread.
#[cfg(windows)]
fn refresh_wanted() {
    let Some(places) = PLACES.get() else {
        return;
    };
    let Some(level) = wanted_level_now(places) else {
        LAST_WANTED.store(u32::MAX, Ordering::Relaxed);
        return;
    };
    LAST_WANTED.store(level, Ordering::Relaxed);
    if NEVER_WANTED.load(Ordering::Relaxed) && level > 0 {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if !queue.iter().any(|a| matches!(a, Action::Wanted(0))) {
            queue.push_back(Action::Wanted(0));
        }
    }
}

/// The returns the hook has taken, per thread: the title's update thread
/// pushes one per call of `CheatsUpdate` and pops one per return.
#[cfg(windows)]
thread_local! {
    static RETURNS: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs before `CheatsUpdate`: takes its return, so it comes back through
/// our stub.
#[cfg(windows)]
unsafe extern "C" fn before_cheats_update(regs: *mut crate::callhook::Regs) {
    // SAFETY: the thunk's saved registers.
    let regs = unsafe { &mut *regs };
    RETURNS.with(|stack| {
        if let Ok(mut stack) = stack.try_borrow_mut() {
            stack.push(regs.ret);
        }
    });
    let stub = AFTER_STUB.load(Ordering::Relaxed);
    if stub != 0 {
        regs.ret = stub as u64;
    }
    // If the stub is not made yet the return is left alone: the hook runs
    // the original and drains nothing. That cannot happen — `start` makes
    // the stub before installing the hook — but the code stays safe if it
    // does.
}

/// Runs when `CheatsUpdate` returns: hands the real return address back,
/// then refreshes the wanted level and drains the queue, on the title's
/// thread.
#[cfg(windows)]
unsafe extern "C" fn after_cheats_update(_rax: u64, slot: *mut u64) {
    let real = RETURNS.with(|stack| {
        stack
            .try_borrow_mut()
            .ok()
            .and_then(|mut stack| stack.pop())
    });
    if let Some(real) = real {
        // SAFETY: the stub's slot.
        unsafe { *slot = real };
    }
    // The return is handed back first, so the work below cannot lose it.
    // (The stack cannot be empty here: every call pushes one, on this
    // thread, and every return pops one.)
    refresh_wanted();
    drain_queue();
}

/// The start summary: the places found and the natives, for the log.
#[cfg(windows)]
fn summarise(natives: &Natives) -> String {
    let mut missing = Vec::new();
    if natives.player_ped_id.is_none() {
        missing.push("ped");
    }
    if natives.get_entity_coords.is_none() {
        missing.push("position");
    }
    if natives.set_entity_coords.is_none() {
        missing.push("teleport");
    }
    if natives.clear_player_wanted_level.is_none() {
        missing.push("clear");
    }
    if missing.is_empty() {
        format!("mod menu: {} places, natives 4/4", PATTERNS.len())
    } else {
        format!(
            "mod menu: {} places, natives {}/4 (no {})",
            PATTERNS.len(),
            natives.found(),
            missing.join(", ")
        )
    }
}

/// The install itself; `start` records its outcome for the menu.
#[cfg(windows)]
unsafe fn start_inner(base: usize, size: usize) -> Result<String, String> {
    let view = ImageView::new(base, size);
    let places = resolve(&view).map_err(|why| format!("places: {why}"))?;
    let natives = find_natives(&view);
    let stub = crate::callhook::after_stub(after_cheats_update)
        .map_err(|why| format!("after stub: {why}"))?;
    AFTER_STUB.store(stub, Ordering::Relaxed);
    // SAFETY: the image stays mapped and no title code runs yet (`run.rs`
    // calls this before `spawn_main`); the call site and its target are the
    // pattern-resolved `CheatsUpdate` call.
    unsafe {
        crate::callhook::redirect_call(places.hook_call, places.cheats_update, before_cheats_update)
    }
    .map_err(|why| format!("hook: {why}"))?;
    let summary = summarise(&natives);
    let _ = PLACES.set(places);
    let _ = NATIVES.set(natives);
    INSTALLED.store(true, Ordering::Relaxed);
    Ok(summary)
}

/// Finds the places and the natives, makes the return stub, and installs the
/// hook. Called once, from `run.rs`, before the title's main thread starts,
/// so no title code runs while the call site is rewritten. On failure the
/// menu stays off and the reason is the error.
///
/// # Safety
/// `base` and `size` are the mapped title image, which stays mapped; no
/// title code runs yet.
#[cfg(windows)]
pub unsafe fn start(base: usize, size: usize) -> Result<String, String> {
    // SAFETY: the caller's image, and the caller's promise that no title
    // code runs yet.
    let outcome = unsafe { start_inner(base, size) };
    let note = match &outcome {
        Ok(summary) => summary.clone(),
        Err(why) => format!("NOT INSTALLED: {why}"),
    };
    *INSTALL_NOTE.lock().unwrap_or_else(|e| e.into_inner()) = note;
    outcome
}

impl Action {
    /// A short line for the menu's note, saying what was queued.
    pub fn describe(&self) -> String {
        match self {
            Action::Cheat(n) => format!("QUEUED CHEAT {n}"),
            Action::Wanted(level) => format!("QUEUED WANTED {level}"),
            Action::ClockHour(hour) => format!("QUEUED TIME {hour:02}:00"),
            Action::ClockPause(on) => {
                if *on {
                    "QUEUED FREEZE TIME".to_owned()
                } else {
                    "QUEUED UNFREEZE TIME".to_owned()
                }
            }
            Action::WeatherSet(index) => {
                let name = WEATHER_NAMES.get(*index as usize).copied().unwrap_or("?");
                format!("QUEUED WEATHER {name}")
            }
            Action::WeatherClear => "QUEUED RELEASE WEATHER".to_owned(),
            Action::SavePosition => "QUEUED SAVE POSITION".to_owned(),
            Action::TeleportSaved => "QUEUED TELEPORT TO SAVED".to_owned(),
            Action::JumpAhead(metres) => format!("QUEUED JUMP {metres:.0}M"),
        }
    }
}

/// Queues an action for the title's thread, and says what was queued. If the
/// menu is not installed, says so. The menu thread only ever queues.
#[cfg(windows)]
pub fn ask(action: Action) -> String {
    if !INSTALLED.load(Ordering::Relaxed) {
        return install_note();
    }
    QUEUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back(action);
    action.describe()
}

/// Sets never-wanted on or off, and says so. A flag only: the poll in the
/// `After` routine does the clearing, on the title's thread.
#[cfg(windows)]
pub fn set_never_wanted(on: bool) -> String {
    NEVER_WANTED.store(on, Ordering::Relaxed);
    if on {
        "NEVER WANTED ON".to_owned()
    } else {
        "NEVER WANTED OFF".to_owned()
    }
}

/// Whether never-wanted is on.
#[cfg(windows)]
pub fn never_wanted() -> bool {
    NEVER_WANTED.load(Ordering::Relaxed)
}

/// What the last action the title ran did (or that nothing has run yet).
#[cfg(windows)]
pub fn last_action() -> String {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether the menu is installed (the hook is in).
#[cfg(windows)]
pub fn installed() -> bool {
    INSTALLED.load(Ordering::Relaxed)
}

/// How the install went, or that it did not happen.
#[cfg(windows)]
pub fn install_note() -> String {
    let note = INSTALL_NOTE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if note.is_empty() {
        "NOT INSTALLED".to_owned()
    } else {
        note
    }
}

/// The wanted level as last read on the title's thread, or `None` if it has
/// not been read yet.
#[cfg(windows)]
pub fn wanted_level() -> Option<u32> {
    let level = LAST_WANTED.load(Ordering::Relaxed);
    if level == u32::MAX { None } else { Some(level) }
}

/// The clock's hour, minute and second, or `None` if the menu is not
/// installed.
#[cfg(windows)]
pub fn clock_time() -> Option<(i32, i32, i32)> {
    let places = PLACES.get()?;
    // SAFETY: `clock_time` is a pattern-derived global, in the image; the
    // three `i32`s are read unaligned-safe.
    let hour: i32 = unsafe { read_mem(places.clock_time) };
    let minute: i32 = unsafe { read_mem(places.clock_time + 4) };
    let second: i32 = unsafe { read_mem(places.clock_time + 8) };
    Some((hour, minute, second))
}

/// Whether the clock is frozen.
#[cfg(windows)]
pub fn clock_paused() -> bool {
    let Some(places) = PLACES.get() else {
        return false;
    };
    // SAFETY: `clock_paused` is a pattern-derived global, in the image; the
    // byte is the title's own pause flag.
    let paused: u8 = unsafe { read_mem(places.clock_paused) };
    paused != 0
}

/// The forced weather index (`-1`: none) and the number of weather types, or
/// `None` if the menu is not installed.
#[cfg(windows)]
pub fn weather_info() -> Option<(i32, u32)> {
    let places = PLACES.get()?;
    // SAFETY: `weather_forced` is a pattern-derived global, in the image.
    let forced: i32 = unsafe { read_mem(places.weather_forced) };
    // SAFETY: the weather global's first `u32` is its type count.
    let count: u32 = unsafe { read_mem(places.weather) };
    Some((forced, count))
}

/// The weather table's entry count, or `None` if the menu is not installed.
#[cfg(windows)]
pub fn weather_count() -> Option<u32> {
    weather_info().map(|(_, count)| count)
}

/// The name of a weather type, matched by its name hash against the title's
/// table, or `None` if the index is out of range or the hash matches no
/// known name.
#[cfg(windows)]
pub fn weather_name(index: u32) -> Option<&'static str> {
    let places = PLACES.get()?;
    let count = weather_count()?;
    if index >= count {
        return None;
    }
    // SAFETY: the entry is in the weather table, at the index the count
    // bounds; its first `u32` is the name hash.
    let hash: u32 = unsafe { read_mem(places.weather_types + index as usize * 0x38) };
    WEATHER_NAMES
        .iter()
        .find(|name| joaat(name.as_bytes()) == hash)
        .copied()
}

/// The player's position from the title's own matrix (`+0x70`), or `None`
/// before the player exists. Relative to the title's own origin, not world
/// coordinates: the menu says so.
#[cfg(windows)]
pub fn raw_position() -> Option<[f32; 3]> {
    let places = PLACES.get()?;
    let ped = read_player_ped(places)?;
    // SAFETY: the position is three floats in the ped's matrix, at the
    // offset mandy gives (+0x70), read unaligned-safe.
    let x: f32 = unsafe { read_mem(ped + 0x70) };
    let y: f32 = unsafe { read_mem(ped + 0x74) };
    let z: f32 = unsafe { read_mem(ped + 0x78) };
    Some([x, y, z])
}

/// The saved position, for the teleport.
#[cfg(windows)]
pub fn saved_position() -> Option<(f32, f32, f32)> {
    *SAVED_POS.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_matches_the_reference_values() {
        // Pinned against an independent Python implementation of the same
        // hash, so a drift in either shows up here.
        assert_eq!(joaat(b"RAIN"), 0x48bf_72a9);
        assert_eq!(joaat(b"THUNDER"), 0x44ed_b314);
        assert_eq!(joaat(b"EXTRASUNNY"), 0xe082_bea7);
        assert_eq!(joaat(b""), 0);
        assert_eq!(joaat(b"a"), 0xca2e_9442);
    }

    #[test]
    fn joaat_gives_each_weather_name_its_own_hash() {
        let mut hashes: Vec<u32> = WEATHER_NAMES.iter().map(|n| joaat(n.as_bytes())).collect();
        hashes.sort_unstable();
        hashes.dedup();
        assert_eq!(hashes.len(), WEATHER_NAMES.len());
    }

    #[test]
    fn joaat_is_case_sensitive() {
        assert_ne!(joaat(b"RAIN"), joaat(b"rain"));
    }

    #[test]
    fn parse_pattern_reads_hex_and_wildcards() {
        assert_eq!(
            parse_pattern("48 8B ?? 10"),
            Ok(vec![Some(0x48), Some(0x8B), None, Some(0x10)])
        );
        assert_eq!(parse_pattern("??"), Ok(vec![None]));
        assert_eq!(parse_pattern("ff"), Ok(vec![Some(0xFF)]));
    }

    #[test]
    fn parse_pattern_rejects_an_empty_pattern_and_bad_hex() {
        assert!(parse_pattern("").is_err());
        assert!(parse_pattern("ZZ").is_err());
        assert!(parse_pattern("48 100").is_err());
    }

    #[test]
    fn scan_bytes_finds_every_match() {
        let haystack = [0, 0x48, 0x8B, 0x10, 0, 0x48, 0x8B, 0x10];
        let needle = [Some(0x48), Some(0x8B), Some(0x10)];
        assert_eq!(scan_bytes(&haystack, &needle), vec![1, 5]);
        let wild = [Some(0x48), None, Some(0x10)];
        assert_eq!(scan_bytes(&haystack, &wild), vec![1, 5]);
        assert!(scan_bytes(&haystack, &[Some(0xFF)]).is_empty());
    }

    #[test]
    fn scan_bytes_finds_nothing_without_a_fixed_byte() {
        let haystack = [1, 2, 3];
        assert!(scan_bytes(&haystack, &[None, None]).is_empty());
        assert!(scan_bytes(&haystack, &[]).is_empty());
        assert!(scan_bytes(&haystack, &[Some(1), Some(2), Some(3), Some(4)]).is_empty());
    }

    #[test]
    fn find_unique_accepts_one_match_only() {
        let haystack = [0, 0x48, 0x8B, 0x10, 0];
        assert_eq!(find_unique(&haystack, &[Some(0x48), Some(0x8B)]), Ok(1));
        assert!(find_unique(&haystack, &[Some(0xFF)]).is_err());
        assert!(find_unique(&haystack, &[Some(0)]).is_err());
    }

    #[test]
    fn actions_round_trip_through_the_payload() {
        let actions = [
            Action::Cheat(2),
            Action::Wanted(3),
            Action::ClockHour(15),
            Action::ClockPause(true),
            Action::ClockPause(false),
            Action::WeatherSet(5),
            Action::WeatherClear,
            Action::SavePosition,
            Action::TeleportSaved,
            Action::JumpAhead(10.0),
        ];
        for action in actions {
            assert_eq!(decode_action(&encode_action(action)), Some(action));
        }
    }

    #[test]
    fn decode_rejects_an_unknown_discriminant() {
        assert_eq!(decode_action(&[0, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(decode_action(&[99, 0, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn describe_says_what_was_queued() {
        assert!(Action::Cheat(2).describe().contains("CHEAT"));
        assert!(Action::Wanted(0).describe().contains("WANTED"));
        assert!(Action::WeatherSet(5).describe().contains("RAIN"));
        assert!(Action::JumpAhead(10.0).describe().contains("JUMP"));
    }
}
