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
//! natives the menu looks for are the `NATIVES` fields below, each a hash from
//! that same database; `docs/mod-menu.md` lists them with their hashes.
//!
//! # What is deliberately not here
//!
//! No aimbot, triggerbot, ESP, wallhack, aim-assist or any target-lock
//! automation, at any depth. The menu does hold `SET_ENTITY_INVINCIBLE` for
//! the player and their vehicle: that is a single-player trainer switch the
//! player asked for, not combat automation. No spawn by model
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

/// The build the running DLL is: the version is compiled in, so a stale DLL
/// in `victory\mods` can be told apart from the current build by the menu
/// footer and the log.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The natives this build looks for, for the build line.
pub const NATIVE_TOTAL: usize = 60;

/// How many of them the running title answered, set at install.
#[cfg(windows)]
static FOUND_NATIVES: AtomicUsize = AtomicUsize::new(0);

/// The build line: version and native count, shown in the footer and the log.
pub fn build_line() -> String {
    let found = FOUND_NATIVES.load(Ordering::Relaxed);
    format!("v{VERSION} \u{b7} natives {found}/{NATIVE_TOTAL}")
}

/// Whether the menu is on: active by default when loaded as a mod DLL from
/// `victory\mods`, and disabled only if `VICTORY_MOD_MENU=0`.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(SWITCH).is_none_or(|v| v != "0"))
}

/// The weapons the menu can select by name. The id is the joaat hash of the
/// name (as the title's own weapon ids are), and the ped must own the weapon
/// for the switch to do anything.
pub const WEAPONS: [(&str, &str); 5] = [
    ("Pistol", "WEAPON_PISTOL"),
    ("SMG", "WEAPON_SMG"),
    ("Carbine", "WEAPON_CARBINERIFLE"),
    ("Shotgun", "WEAPON_PUMPSHOTGUN"),
    ("Sniper", "WEAPON_SNIPERRIFLE"),
];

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

/// A switch the menu keeps, re-applied while it is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Invincible,
    PoliceIgnore,
    VehicleInvincible,
    NoTracking,
    Tyres,
    NeverWanted,
    ClockPaused,
    Invisible,
    NoRagdoll,
    IgnoreEveryone,
    NoCollision,
    Flight,
    Stamina,
    Seatbelt,
    InfiniteClip,
    EngineOn,
    DoorsLocked,
    LightsOn,
    FullBeam,
    Hazards,
    Alarm,
    Undriveable,
    StuntJumps,
}

/// A number the menu keeps and Left/Right change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slider {
    Wanted,
    Hour,
    Weather,
    MaxWanted,
    Accuracy,
    MoveRate,
    FlightSpeed,
    Gravity,
    TimeScale,
    Density,
    CashIncrease,
}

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
    /// The player never takes damage (`true`) or is damageable again.
    SetInvincible(bool),
    /// Police ignore the player (`true`) or watch them again.
    SetPoliceIgnore(bool),
    /// The vehicle the player is in never takes damage (`true`).
    SetVehicleInvincible(bool),
    /// No one can track or target the car (`true`).
    SetVehicleNoTracking(bool),
    /// The car's tyres never burst (`true`).
    SetVehicleTyres(bool),
    /// Restore the player's health to its maximum.
    RefillHealth,
    /// Put the car the player is in back to full body and engine health.
    RepairVehicle,
    /// Set the clock to this hour and minute, second zero.
    ClockTime(i32, i32),
    /// Hide the player from the world (`true`) or show them again.
    SetInvisible(bool),
    /// The player never ragdolls (`true`).
    SetNoRagdoll(bool),
    /// Everyone ignores the player (`true`).
    SetIgnored(bool),
    /// The player passes through the world (`true`).
    SetNoCollision(bool),
    /// Run and swim at this multiple of the normal speed.
    SetMoveRate(f32),
    /// How accurately the player shoots, 0-100.
    SetAccuracy(i32),
    /// Clear blood and dirt from the player.
    CleanPlayer,
    /// The highest wanted level the player can reach, 0-5.
    SetMaxWanted(i32),
    /// Refill the player's stamina.
    RestoreStamina,
    /// Put the car the player is in back on its wheels.
    FlipVehicle,
    /// Push the car the player is in forward.
    BoostVehicle,
    /// Bring the car the player is in to a stop.
    StopVehicle,
    /// Engine on (`true`) or off.
    SetEngine(bool),
    /// Lock the car's doors (`true`) or unlock them.
    SetDoorsLocked(bool),
    /// Car lights on (`true`) or off.
    SetLights(bool),
    /// Full beam on (`true`) or off.
    SetFullBeam(bool),
    /// Hazards on (`true`) or off.
    SetHazards(bool),
    /// Clean the car the player is in.
    CleanVehicle,
    /// The car alarm on (`true`) or off.
    SetAlarm(bool),
    /// The car cannot be driven (`true`).
    SetUndriveable(bool),
    /// The player cannot be knocked out of the car (`true`).
    SetSeatbelt(bool),
    /// Put the player in the closest car.
    EnterNearestVehicle,
    /// Blow up the car the player is in.
    ExplodeVehicle,
    /// Gravity level: 0 normal, 1 low, 2 very low, 3 moon.
    SetGravity(i32),
    /// Game speed, 0.5-2.0.
    SetTimeScale(f32),
    /// Whether stunt jumps can trigger.
    SetStuntJumps(bool),
    /// Remove everything within 50 m.
    ClearArea,
    /// An explosion eight metres ahead.
    ExplosionAhead,
    /// Ped density multiplier for this frame, 0-1.
    SetDensity(f32),
    /// The player never reloads.
    SetInfiniteClip(bool),
    /// Teleport to the map waypoint.
    WaypointTeleport,
    /// Save the player's position into slot `n`.
    SaveSlot(i32),
    /// Teleport to slot `n`.
    LoadSlot(i32),
    /// Move the player up (or down, negative) by this many metres.
    JumpVertical(f32),
    /// Run the title's cheat `n` and record what changed, for the probe page.
    CheatProbe(u32),
    /// Read-only: log the player's inventory and stat cash data, and change
    /// nothing.
    ProbeCash,
    /// Increase spendable cash by a bounded amount, verifying and rolling back
    /// the change unless the combined balance reads back exactly.
    IncreaseMoney(u32),
    /// Turn every held switch off and restore normal physics (panic reset).
    PanicReset,
    /// The "fun" preset: the harmless, visible trainer switches on.
    FunState,
    /// Move the closest vehicle to the player.
    BringVehicle,
    /// Move the closest vehicle to the map waypoint.
    VehicleToWaypoint,
    /// Switch to one of the weapons in `WEAPONS` (if the ped owns it).
    SelectWeapon(u32),
    /// A velocity impulse, for the super jump.
    SuperJump,
    /// Keep a directional flight mode active.
    SetFlight(bool),
    /// Apply one flight-control update from the key watcher.
    FlightMove,
}

fn valid_cash_increase(amount: u32) -> bool {
    (crate::config::CASH_INCREASE_MIN..=crate::config::CASH_INCREASE_MAX).contains(&amount)
        && amount % crate::config::CASH_INCREASE_STEP == 0
}

fn checked_cash_target(current: i32, increase: u32) -> Option<i32> {
    if current < 0 || !valid_cash_increase(increase) {
        return None;
    }
    current.checked_add(i32::try_from(increase).ok()?)
}

pub(crate) const FLIGHT_FORWARD: u32 = 1 << 0;
pub(crate) const FLIGHT_BACKWARD: u32 = 1 << 1;
pub(crate) const FLIGHT_LEFT: u32 = 1 << 2;
pub(crate) const FLIGHT_RIGHT: u32 = 1 << 3;
pub(crate) const FLIGHT_UP: u32 = 1 << 4;
pub(crate) const FLIGHT_DOWN: u32 = 1 << 5;

fn flight_velocity(forward: (f32, f32), input: u32, speed: f32) -> Option<(f32, f32, f32)> {
    let (forward_x, forward_y) = forward;
    if !forward_x.is_finite()
        || !forward_y.is_finite()
        || !speed.is_finite()
        || !(crate::config::FLIGHT_SPEED_MIN as f32..=crate::config::FLIGHT_SPEED_MAX as f32)
            .contains(&speed)
    {
        return None;
    }
    let heading_length = forward_x.hypot(forward_y);
    if heading_length <= f32::EPSILON {
        return None;
    }
    let forward = (forward_x / heading_length, forward_y / heading_length);
    let right = (forward.1, -forward.0);
    let mut x = 0.0;
    let mut y = 0.0;
    if input & FLIGHT_FORWARD != 0 {
        x += forward.0;
        y += forward.1;
    }
    if input & FLIGHT_BACKWARD != 0 {
        x -= forward.0;
        y -= forward.1;
    }
    if input & FLIGHT_LEFT != 0 {
        x -= right.0;
        y -= right.1;
    }
    if input & FLIGHT_RIGHT != 0 {
        x += right.0;
        y += right.1;
    }
    let length = x.hypot(y);
    if length > 0.0 {
        let scale = speed / length;
        x *= scale;
        y *= scale;
    }
    let vertical = match (input & FLIGHT_UP != 0, input & FLIGHT_DOWN != 0) {
        (true, false) => speed,
        (false, true) => -speed,
        _ => 0.0,
    };
    Some((x, y, vertical))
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
const PAYLOAD_SET_INVINCIBLE: u32 = 10;
const PAYLOAD_SET_POLICE_IGNORE: u32 = 11;
const PAYLOAD_SET_VEHICLE_INVINCIBLE: u32 = 12;
const PAYLOAD_SET_VEHICLE_NO_TRACKING: u32 = 13;
const PAYLOAD_SET_VEHICLE_TYRES: u32 = 14;
const PAYLOAD_REFILL_HEALTH: u32 = 15;
const PAYLOAD_REPAIR_VEHICLE: u32 = 16;
const PAYLOAD_CLOCK_TIME: u32 = 18;
const PAYLOAD_SET_INVISIBLE: u32 = 19;
const PAYLOAD_SET_NO_RAGDOLL: u32 = 20;
const PAYLOAD_SET_IGNORED: u32 = 21;
const PAYLOAD_SET_NO_COLLISION: u32 = 22;
const PAYLOAD_SET_MOVE_RATE: u32 = 23;
const PAYLOAD_SET_ACCURACY: u32 = 24;
const PAYLOAD_CLEAN_PLAYER: u32 = 25;
const PAYLOAD_SET_MAX_WANTED: u32 = 26;
const PAYLOAD_RESTORE_STAMINA: u32 = 27;
const PAYLOAD_FLIP_VEHICLE: u32 = 28;
const PAYLOAD_BOOST_VEHICLE: u32 = 29;
const PAYLOAD_STOP_VEHICLE: u32 = 30;
const PAYLOAD_SET_ENGINE: u32 = 31;
const PAYLOAD_SET_DOORS_LOCKED: u32 = 32;
const PAYLOAD_SET_LIGHTS: u32 = 33;
const PAYLOAD_SET_FULL_BEAM: u32 = 34;
const PAYLOAD_SET_HAZARDS: u32 = 35;
const PAYLOAD_CLEAN_VEHICLE: u32 = 36;
const PAYLOAD_SET_ALARM: u32 = 37;
const PAYLOAD_SET_UNDRIVEABLE: u32 = 38;
const PAYLOAD_SET_SEATBELT: u32 = 39;
const PAYLOAD_ENTER_NEAREST_VEHICLE: u32 = 40;
const PAYLOAD_EXPLODE_VEHICLE: u32 = 41;
const PAYLOAD_SET_GRAVITY: u32 = 42;
const PAYLOAD_SET_TIME_SCALE: u32 = 43;
const PAYLOAD_SET_STUNT_JUMPS: u32 = 44;
const PAYLOAD_CLEAR_AREA: u32 = 45;
const PAYLOAD_EXPLOSION_AHEAD: u32 = 46;
const PAYLOAD_SET_DENSITY: u32 = 47;
const PAYLOAD_SET_INFINITE_CLIP: u32 = 48;
const PAYLOAD_WAYPOINT_TELEPORT: u32 = 49;
const PAYLOAD_SAVE_SLOT: u32 = 50;
const PAYLOAD_LOAD_SLOT: u32 = 51;
const PAYLOAD_JUMP_VERTICAL: u32 = 52;
const PAYLOAD_CHEAT_PROBE: u32 = 53;
const PAYLOAD_CASH_PROBE: u32 = 54;
const PAYLOAD_PANIC_RESET: u32 = 55;
const PAYLOAD_FUN_STATE: u32 = 56;
const PAYLOAD_BRING_VEHICLE: u32 = 57;
const PAYLOAD_VEHICLE_TO_WAYPOINT: u32 = 58;
const PAYLOAD_SELECT_WEAPON: u32 = 59;
const PAYLOAD_SUPER_JUMP: u32 = 60;
const PAYLOAD_CASH_INCREASE: u32 = 61;
const PAYLOAD_SET_FLIGHT: u32 = 62;
const PAYLOAD_FLIGHT_MOVE: u32 = 63;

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
        Action::SetInvincible(on) => {
            payload[0] = PAYLOAD_SET_INVINCIBLE;
            payload[1] = u32::from(on);
        }
        Action::SetPoliceIgnore(on) => {
            payload[0] = PAYLOAD_SET_POLICE_IGNORE;
            payload[1] = u32::from(on);
        }
        Action::SetVehicleInvincible(on) => {
            payload[0] = PAYLOAD_SET_VEHICLE_INVINCIBLE;
            payload[1] = u32::from(on);
        }
        Action::SetVehicleNoTracking(on) => {
            payload[0] = PAYLOAD_SET_VEHICLE_NO_TRACKING;
            payload[1] = u32::from(on);
        }
        Action::SetVehicleTyres(on) => {
            payload[0] = PAYLOAD_SET_VEHICLE_TYRES;
            payload[1] = u32::from(on);
        }
        Action::RefillHealth => payload[0] = PAYLOAD_REFILL_HEALTH,
        Action::RepairVehicle => payload[0] = PAYLOAD_REPAIR_VEHICLE,
        Action::ProbeCash => payload[0] = PAYLOAD_CASH_PROBE,
        Action::IncreaseMoney(amount) => {
            payload[0] = PAYLOAD_CASH_INCREASE;
            payload[1] = amount;
        }
        Action::SetFlight(on) => {
            payload[0] = PAYLOAD_SET_FLIGHT;
            payload[1] = u32::from(on);
        }
        Action::FlightMove => payload[0] = PAYLOAD_FLIGHT_MOVE,
        Action::PanicReset => payload[0] = PAYLOAD_PANIC_RESET,
        Action::FunState => payload[0] = PAYLOAD_FUN_STATE,
        Action::BringVehicle => payload[0] = PAYLOAD_BRING_VEHICLE,
        Action::VehicleToWaypoint => payload[0] = PAYLOAD_VEHICLE_TO_WAYPOINT,
        Action::SelectWeapon(index) => {
            payload[0] = PAYLOAD_SELECT_WEAPON;
            payload[1] = index;
        }
        Action::SuperJump => payload[0] = PAYLOAD_SUPER_JUMP,
        Action::ClockTime(hour, minute) => {
            payload[0] = PAYLOAD_CLOCK_TIME;
            payload[1] = hour as u32;
            payload[2] = minute as u32;
        }
        Action::SetInvisible(on) => {
            payload[0] = PAYLOAD_SET_INVISIBLE;
            payload[1] = u32::from(on);
        }
        Action::SetNoRagdoll(on) => {
            payload[0] = PAYLOAD_SET_NO_RAGDOLL;
            payload[1] = u32::from(on);
        }
        Action::SetIgnored(on) => {
            payload[0] = PAYLOAD_SET_IGNORED;
            payload[1] = u32::from(on);
        }
        Action::SetNoCollision(on) => {
            payload[0] = PAYLOAD_SET_NO_COLLISION;
            payload[1] = u32::from(on);
        }
        Action::SetMoveRate(rate) => {
            payload[0] = PAYLOAD_SET_MOVE_RATE;
            payload[1] = rate.to_bits();
        }
        Action::SetAccuracy(value) => {
            payload[0] = PAYLOAD_SET_ACCURACY;
            payload[1] = value as u32;
        }
        Action::CleanPlayer => payload[0] = PAYLOAD_CLEAN_PLAYER,
        Action::SetMaxWanted(level) => {
            payload[0] = PAYLOAD_SET_MAX_WANTED;
            payload[1] = level as u32;
        }
        Action::RestoreStamina => payload[0] = PAYLOAD_RESTORE_STAMINA,
        Action::FlipVehicle => payload[0] = PAYLOAD_FLIP_VEHICLE,
        Action::BoostVehicle => payload[0] = PAYLOAD_BOOST_VEHICLE,
        Action::StopVehicle => payload[0] = PAYLOAD_STOP_VEHICLE,
        Action::SetEngine(on) => {
            payload[0] = PAYLOAD_SET_ENGINE;
            payload[1] = u32::from(on);
        }
        Action::SetDoorsLocked(on) => {
            payload[0] = PAYLOAD_SET_DOORS_LOCKED;
            payload[1] = u32::from(on);
        }
        Action::SetLights(on) => {
            payload[0] = PAYLOAD_SET_LIGHTS;
            payload[1] = u32::from(on);
        }
        Action::SetFullBeam(on) => {
            payload[0] = PAYLOAD_SET_FULL_BEAM;
            payload[1] = u32::from(on);
        }
        Action::SetHazards(on) => {
            payload[0] = PAYLOAD_SET_HAZARDS;
            payload[1] = u32::from(on);
        }
        Action::CleanVehicle => payload[0] = PAYLOAD_CLEAN_VEHICLE,
        Action::SetAlarm(on) => {
            payload[0] = PAYLOAD_SET_ALARM;
            payload[1] = u32::from(on);
        }
        Action::SetUndriveable(on) => {
            payload[0] = PAYLOAD_SET_UNDRIVEABLE;
            payload[1] = u32::from(on);
        }
        Action::SetSeatbelt(on) => {
            payload[0] = PAYLOAD_SET_SEATBELT;
            payload[1] = u32::from(on);
        }
        Action::EnterNearestVehicle => payload[0] = PAYLOAD_ENTER_NEAREST_VEHICLE,
        Action::ExplodeVehicle => payload[0] = PAYLOAD_EXPLODE_VEHICLE,
        Action::SetGravity(level) => {
            payload[0] = PAYLOAD_SET_GRAVITY;
            payload[1] = level as u32;
        }
        Action::SetTimeScale(scale) => {
            payload[0] = PAYLOAD_SET_TIME_SCALE;
            payload[1] = scale.to_bits();
        }
        Action::SetStuntJumps(on) => {
            payload[0] = PAYLOAD_SET_STUNT_JUMPS;
            payload[1] = u32::from(on);
        }
        Action::ClearArea => payload[0] = PAYLOAD_CLEAR_AREA,
        Action::ExplosionAhead => payload[0] = PAYLOAD_EXPLOSION_AHEAD,
        Action::SetDensity(value) => {
            payload[0] = PAYLOAD_SET_DENSITY;
            payload[1] = value.to_bits();
        }
        Action::SetInfiniteClip(on) => {
            payload[0] = PAYLOAD_SET_INFINITE_CLIP;
            payload[1] = u32::from(on);
        }
        Action::WaypointTeleport => payload[0] = PAYLOAD_WAYPOINT_TELEPORT,
        Action::SaveSlot(n) => {
            payload[0] = PAYLOAD_SAVE_SLOT;
            payload[1] = n as u32;
        }
        Action::LoadSlot(n) => {
            payload[0] = PAYLOAD_LOAD_SLOT;
            payload[1] = n as u32;
        }
        Action::JumpVertical(metres) => {
            payload[0] = PAYLOAD_JUMP_VERTICAL;
            payload[1] = metres.to_bits();
        }
        Action::CheatProbe(n) => {
            payload[0] = PAYLOAD_CHEAT_PROBE;
            payload[1] = n;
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
        PAYLOAD_SET_INVINCIBLE => Action::SetInvincible(payload[1] != 0),
        PAYLOAD_SET_POLICE_IGNORE => Action::SetPoliceIgnore(payload[1] != 0),
        PAYLOAD_SET_VEHICLE_INVINCIBLE => Action::SetVehicleInvincible(payload[1] != 0),
        PAYLOAD_SET_VEHICLE_NO_TRACKING => Action::SetVehicleNoTracking(payload[1] != 0),
        PAYLOAD_SET_VEHICLE_TYRES => Action::SetVehicleTyres(payload[1] != 0),
        PAYLOAD_REFILL_HEALTH => Action::RefillHealth,
        PAYLOAD_REPAIR_VEHICLE => Action::RepairVehicle,
        PAYLOAD_CASH_PROBE => Action::ProbeCash,
        PAYLOAD_CASH_INCREASE => Action::IncreaseMoney(payload[1]),
        PAYLOAD_SET_FLIGHT => Action::SetFlight(payload[1] != 0),
        PAYLOAD_FLIGHT_MOVE => Action::FlightMove,
        PAYLOAD_PANIC_RESET => Action::PanicReset,
        PAYLOAD_FUN_STATE => Action::FunState,
        PAYLOAD_BRING_VEHICLE => Action::BringVehicle,
        PAYLOAD_VEHICLE_TO_WAYPOINT => Action::VehicleToWaypoint,
        PAYLOAD_SELECT_WEAPON => Action::SelectWeapon(payload[1]),
        PAYLOAD_SUPER_JUMP => Action::SuperJump,
        PAYLOAD_CLOCK_TIME => Action::ClockTime(payload[1] as i32, payload[2] as i32),
        PAYLOAD_SET_INVISIBLE => Action::SetInvisible(payload[1] != 0),
        PAYLOAD_SET_NO_RAGDOLL => Action::SetNoRagdoll(payload[1] != 0),
        PAYLOAD_SET_IGNORED => Action::SetIgnored(payload[1] != 0),
        PAYLOAD_SET_NO_COLLISION => Action::SetNoCollision(payload[1] != 0),
        PAYLOAD_SET_MOVE_RATE => Action::SetMoveRate(f32::from_bits(payload[1])),
        PAYLOAD_SET_ACCURACY => Action::SetAccuracy(payload[1] as i32),
        PAYLOAD_CLEAN_PLAYER => Action::CleanPlayer,
        PAYLOAD_SET_MAX_WANTED => Action::SetMaxWanted(payload[1] as i32),
        PAYLOAD_RESTORE_STAMINA => Action::RestoreStamina,
        PAYLOAD_FLIP_VEHICLE => Action::FlipVehicle,
        PAYLOAD_BOOST_VEHICLE => Action::BoostVehicle,
        PAYLOAD_STOP_VEHICLE => Action::StopVehicle,
        PAYLOAD_SET_ENGINE => Action::SetEngine(payload[1] != 0),
        PAYLOAD_SET_DOORS_LOCKED => Action::SetDoorsLocked(payload[1] != 0),
        PAYLOAD_SET_LIGHTS => Action::SetLights(payload[1] != 0),
        PAYLOAD_SET_FULL_BEAM => Action::SetFullBeam(payload[1] != 0),
        PAYLOAD_SET_HAZARDS => Action::SetHazards(payload[1] != 0),
        PAYLOAD_CLEAN_VEHICLE => Action::CleanVehicle,
        PAYLOAD_SET_ALARM => Action::SetAlarm(payload[1] != 0),
        PAYLOAD_SET_UNDRIVEABLE => Action::SetUndriveable(payload[1] != 0),
        PAYLOAD_SET_SEATBELT => Action::SetSeatbelt(payload[1] != 0),
        PAYLOAD_ENTER_NEAREST_VEHICLE => Action::EnterNearestVehicle,
        PAYLOAD_EXPLODE_VEHICLE => Action::ExplodeVehicle,
        PAYLOAD_SET_GRAVITY => Action::SetGravity(payload[1] as i32),
        PAYLOAD_SET_TIME_SCALE => Action::SetTimeScale(f32::from_bits(payload[1])),
        PAYLOAD_SET_STUNT_JUMPS => Action::SetStuntJumps(payload[1] != 0),
        PAYLOAD_CLEAR_AREA => Action::ClearArea,
        PAYLOAD_EXPLOSION_AHEAD => Action::ExplosionAhead,
        PAYLOAD_SET_DENSITY => Action::SetDensity(f32::from_bits(payload[1])),
        PAYLOAD_SET_INFINITE_CLIP => Action::SetInfiniteClip(payload[1] != 0),
        PAYLOAD_WAYPOINT_TELEPORT => Action::WaypointTeleport,
        PAYLOAD_SAVE_SLOT => Action::SaveSlot(payload[1] as i32),
        PAYLOAD_LOAD_SLOT => Action::LoadSlot(payload[1] as i32),
        PAYLOAD_JUMP_VERTICAL => Action::JumpVertical(f32::from_bits(payload[1])),
        PAYLOAD_CHEAT_PROBE => Action::CheatProbe(payload[1]),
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
            .as_chunks::<12>()
            .0
            .iter()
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
    let rel = read_u32_at(view, at + 1)? as i32;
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
    let disp = read_u32_at(view, disp_at)? as i32;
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
    #[allow(dead_code)]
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
        rel32_target(view, wanted_set_at + 24).map_err(|why| format!("wanted_set: {why}"))?;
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
    // the 10-byte `mov dword [rip+..], -1` at +16 (ends at +26).
    let weather_forced = rip_target(view, weather_clear_at + 18, weather_clear_at + 26)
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
/// `SET_ENTITY_INVINCIBLE`: an entity takes no damage.
#[cfg(windows)]
const NATIVE_SET_ENTITY_INVINCIBLE: u64 = 0x3BD9_0347_5A3C_78C9;
/// `SET_ENTITY_CAN_BE_DAMAGED`: the matching damage switch.
#[cfg(windows)]
const NATIVE_SET_ENTITY_CAN_BE_DAMAGED: u64 = 0x46F1_79E0_F2F9_2ADD;
/// `GET_ENTITY_MAX_HEALTH`: the health ceiling to refill to.
#[cfg(windows)]
const NATIVE_GET_ENTITY_MAX_HEALTH: u64 = 0x92E8_F3C3_EA28_A89F;
/// `SET_ENTITY_HEALTH`: restore health.
#[cfg(windows)]
const NATIVE_SET_ENTITY_HEALTH: u64 = 0x7420_54EA_53D8_9812;
/// `SET_POLICE_IGNORE_PLAYER`: police stop responding to the player.
#[cfg(windows)]
const NATIVE_SET_POLICE_IGNORE_PLAYER: u64 = 0x3CDC_5451_252F_7504;
/// `GET_VEHICLE_PED_IS_USING`: the car the player is in.
#[cfg(windows)]
const NATIVE_GET_VEHICLE_PED_IS_USING: u64 = 0xE5D1_5782_9F6B_52FE;
/// `SET_VEHICLE_STRONG`: the car takes far less damage.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_STRONG: u64 = 0x3607_7FC2_54CE_AAEA;
/// `SET_VEHICLE_TYRES_CAN_BURST`: whether the tyres can be shot out.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_TYRES_CAN_BURST: u64 = 0xCAEF_901A_142F_5B16;
/// `SET_VEHICLE_CAN_BE_TARGETTED`: whether the car can be locked onto.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_CAN_BE_TARGETTED: u64 = 0x4BB5_23E9_FADA_B45F;
/// `SET_VEHICLE_BODY_HEALTH`: the car's body health.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_BODY_HEALTH: u64 = 0x0D73_985F_AA33_551B;
/// `SET_VEHICLE_ENGINE_HEALTH`: the car's engine health.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_ENGINE_HEALTH: u64 = 0x74B9_AB10_7423_A466;
/// `SET_PED_MONEY`: the cash a ped holds.
#[cfg(windows)]
const NATIVE_SET_PED_MONEY: u64 = 0x797B_3E4A_5637_69F1;
/// `GET_PED_MONEY`: reading that cash back.
#[cfg(windows)]
const NATIVE_GET_PED_MONEY: u64 = 0x4578_4518_C096_EBA4;
/// `SET_ENTITY_VISIBLE`: hide or show the player.
#[cfg(windows)]
const NATIVE_SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
/// `SET_PED_CAN_RAGDOLL`: whether the ped flops when hit.
#[cfg(windows)]
const NATIVE_SET_PED_CAN_RAGDOLL: u64 = 0xA95A_B1D5_4ED7_C88F;
/// `SET_PED_MOVE_RATE_OVERRIDE`: fast run and swim.
#[cfg(windows)]
const NATIVE_SET_PED_MOVE_RATE_OVERRIDE: u64 = 0x5AF5_C62E_F7A4_07F0;
/// `SET_EVERYONE_IGNORE_PLAYER`: nobody reacts to the player.
#[cfg(windows)]
const NATIVE_SET_EVERYONE_IGNORE_PLAYER: u64 = 0x76DA_47AD_CB9C_F589;
/// `SET_MAX_WANTED_LEVEL`: the wanted ceiling.
#[cfg(windows)]
const NATIVE_SET_MAX_WANTED_LEVEL: u64 = 0x11DC_91E6_D75B_42D3;
/// `SET_PED_ACCURACY`: how well the player shoots.
#[cfg(windows)]
const NATIVE_SET_PED_ACCURACY: u64 = 0xE2B6_2149_8510_47A3;
/// `CLEAR_PED_BLOOD_DAMAGE`: clean the player up.
#[cfg(windows)]
const NATIVE_CLEAR_PED_BLOOD_DAMAGE: u64 = 0x5A5B_A7E8_701D_D98A;
/// `_RESTORE_PED_STAMINA`: refill stamina.
#[cfg(windows)]
const NATIVE_RESTORE_PED_STAMINA: u64 = 0x7640_5DE0_98A9_7F2F;
/// `_GET_PED_MAX_STAMINA`: the stamina ceiling.
#[cfg(windows)]
const NATIVE_GET_PED_MAX_STAMINA: u64 = 0x49EC_11AA_34BD_501D;
/// `SET_ENTITY_COLLISION`: whether the player collides with the world.
#[cfg(windows)]
const NATIVE_SET_ENTITY_COLLISION: u64 = 0xF6BA_C473_0990_7DF6;
/// `SET_VEHICLE_ON_GROUND_PROPERLY`: flip a car back onto its wheels.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_ON_GROUND_PROPERLY: u64 = 0xFE1F_80AD_8D9C_CCDA;
/// `SET_VEHICLE_FORWARD_SPEED`: boost or stop the car.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_FORWARD_SPEED: u64 = 0x60ED_0918_0606_D50B;
/// `MODIFY_VEHICLE_TOP_SPEED`: raise the car's top speed.
#[cfg(windows)]
const NATIVE_MODIFY_VEHICLE_TOP_SPEED: u64 = 0x8B35_3295_CA52_6C73;
/// `SET_VEHICLE_ENGINE_ON`: engine on or off.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_ENGINE_ON: u64 = 0x3465_D187_49B3_05EB;
/// `SET_VEHICLE_DOORS_LOCKED`: lock or unlock the doors.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_DOORS_LOCKED: u64 = 0xF8A2_AA26_6908_7595;
/// `SET_VEHICLE_LIGHTS`: car lights on or off.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_LIGHTS: u64 = 0x6AD3_5182_9D60_F5F1;
/// `SET_VEHICLE_FULLBEAM`: full beam.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_FULLBEAM: u64 = 0x9408_EC23_8C9C_66B2;
/// `SET_VEHICLE_INDICATOR_LIGHTS`: left and right indicators (hazards).
#[cfg(windows)]
const NATIVE_SET_VEHICLE_INDICATOR_LIGHTS: u64 = 0x1561_A233_A564_614A;
/// `SET_VEHICLE_DIRT_LEVEL`: clean a car.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_DIRT_LEVEL: u64 = 0x116E_A2F5_8A73_CB9F;
/// `SET_VEHICLE_ALARM`: the car alarm.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_ALARM: u64 = 0xAF1B_44AD_E11A_2AB3;
/// `SET_VEHICLE_UNDRIVEABLE`: make a car undriveable.
#[cfg(windows)]
const NATIVE_SET_VEHICLE_UNDRIVEABLE: u64 = 0x8EC5_D56B_9177_B454;
/// `SET_PED_CAN_BE_KNOCKED_OFF_VEHICLE`: the seatbelt.
#[cfg(windows)]
const NATIVE_SET_PED_CAN_BE_KNOCKED_OFF_VEHICLE: u64 = 0xE4B8_83B7_859A_CA96;
/// `SET_PED_INTO_VEHICLE`: put the player in a car.
#[cfg(windows)]
const NATIVE_SET_PED_INTO_VEHICLE: u64 = 0x61E3_F9C2_08A4_F29D;
/// `GET_CLOSEST_VEHICLE`: the nearest car to a point.
#[cfg(windows)]
const NATIVE_GET_CLOSEST_VEHICLE: u64 = 0xC9BA_E7E4_AD0B_A2FC;
/// `SET_GRAVITY_LEVEL`: 0 normal, 1 low, 2 very low, 3 moon.
#[cfg(windows)]
const NATIVE_SET_GRAVITY_LEVEL: u64 = 0x469B_4D71_49A5_CD26;
/// `SET_TIME_SCALE`: game speed.
#[cfg(windows)]
const NATIVE_SET_TIME_SCALE: u64 = 0xAF7A_B7A9_697D_509F;
/// `SET_STUNT_JUMPS_CAN_TRIGGER`: stunt jumps on or off.
#[cfg(windows)]
const NATIVE_SET_STUNT_JUMPS_CAN_TRIGGER: u64 = 0x58B0_86DF_D377_A745;
/// `CLEAR_AREA`: remove what is around a point.
#[cfg(windows)]
const NATIVE_CLEAR_AREA: u64 = 0x1588_2A4E_C477_D569;
/// `ADD_EXPLOSION`: an explosion at a point.
#[cfg(windows)]
const NATIVE_ADD_EXPLOSION: u64 = 0x6256_DACF_8290_A709;
/// `SET_PED_DENSITY_MULTIPLIER_THIS_FRAME`: how many people walk the streets.
#[cfg(windows)]
const NATIVE_SET_PED_DENSITY: u64 = 0x20E1_0293_D13A_DD21;
/// `_SET_AMBIENT_PED_DENSITY_MULTIPLIER_THIS_FRAME`.
#[cfg(windows)]
const NATIVE_SET_AMBIENT_PED_DENSITY: u64 = 0x1DF5_91DA_54F2_AAC0;
/// `SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME`.
#[cfg(windows)]
const NATIVE_SET_SCENARIO_PED_DENSITY: u64 = 0x5E3F_C767_85AA_9EBC;
/// `_GET_WAYPOINT_COORDS`: where the map waypoint is.
#[cfg(windows)]
const NATIVE_GET_WAYPOINT_COORDS: u64 = 0x3C08_78C4_D64C_F2F8;
/// `SET_PED_INFINITE_AMMO_CLIP`: no reloads.
#[cfg(windows)]
const NATIVE_SET_PED_INFINITE_AMMO_CLIP: u64 = 0x4943_58BE_0455_E1F9;
/// `STAT_ID_GET_INT`: read a story stat (the money mirrors are stats).
#[cfg(windows)]
const NATIVE_STAT_ID_GET_INT: u64 = 0x37FD_10C1_8980_43D5;
/// `STAT_ID_IS_VALID`: whether a stat id exists in this save.
#[cfg(windows)]
const NATIVE_STAT_ID_IS_VALID: u64 = 0xE368_BC00_3B70_1E68;

/// The stat bases for the story money mirrors (joaat of the save's names, from
/// NotHGM/gta6-hash-database `data/save/stat_bases.tsv`).
#[cfg(windows)]
const STAT_MONEY_POCKET: u32 = 0x6CD9_E9F2;
/// `moneyownednowbank`: the BuckMe checking balance.
#[cfg(windows)]
const STAT_MONEY_BANK: u32 = 0xF910_BC27;
/// `moneyownednow`: cash plus checking.
#[cfg(windows)]
const STAT_MONEY_COMBINED: u32 = 0xFAC5_7990;

/// The stat permutations tried for a money stat: the save stores one row per
/// owner, and the runtime permutation is not documented; these are the owner
/// hashes the save's stat rows carry (`story000`, `charjason`, `charlucia`)
/// plus 0 for an unqualified row.
#[cfg(windows)]
const STAT_PERMS: [u32; 4] = [0x0000_0000, 0x5B5E_EFFE, 0x2535_0E5C, 0xB363_4B85];

/// `_INVENTORY_GET_INVENTORY_ID_FROM_PED`: the ped's inventory.
#[cfg(windows)]
const NATIVE_GET_INVENTORY_ID: u64 = 0x5C09_919C_EC2D_CB5D;
/// `_INVENTORY_GET_INVENTORY_ITEM_COUNT_WITH_ITEMID`: how many rows of an
/// item the inventory holds.
#[cfg(windows)]
const NATIVE_INVENTORY_ITEM_COUNT: u64 = 0x0368_8421_1878_0FA2;
/// `INVENTORY_GET_INVENTORY_ITEM`: fills two out buffers for an item.
#[cfg(windows)]
const NATIVE_INVENTORY_GET_ITEM: u64 = 0x3B54_6F76_68FF_1710;
/// `_INVENTORY_GET_FULL_INVENTORY_ITEM_DATA`: the item record for an index.
#[cfg(windows)]
const NATIVE_INVENTORY_ITEM_DATA: u64 = 0x4FC0_409E_FDA5_E4E0;
/// `_INVENTORY_GET_INVENTORY_ITEM_CHILD`: a child row of an item (the money
/// boxes hang under the wallet/bank account rows).
#[cfg(windows)]
const NATIVE_INVENTORY_ITEM_CHILD: u64 = 0xD4C7_C4BB_3265_B7A0;
/// `SET_ENTITY_VELOCITY`: the super jump impulse.
#[cfg(windows)]
const NATIVE_SET_ENTITY_VELOCITY: u64 = 0x9169_2E90_E366_4484;
/// `SET_CURRENT_PED_WEAPON`: switch to a weapon the ped owns.
#[cfg(windows)]
const NATIVE_SET_CURRENT_PED_WEAPON: u64 = 0xAB68_83F3_5209_6D4D;

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InventoryIdResult {
    Ready(i32),
    NotReady,
    Invalid(i32),
}

#[cfg(windows)]
fn inventory_id_result(raw: u64) -> InventoryIdResult {
    match raw as i32 {
        id if id > 0 => InventoryIdResult::Ready(id),
        0 => InventoryIdResult::NotReady,
        invalid => InventoryIdResult::Invalid(invalid),
    }
}

/// The stat id the natives take: two 64-bit hashes. The struct is ours, so
/// its pointer is stable for the duration of the call.
#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct StatId {
    base: u64,
    perm: u64,
}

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
    set_entity_invincible: Option<usize>,
    set_entity_can_be_damaged: Option<usize>,
    get_entity_max_health: Option<usize>,
    set_entity_health: Option<usize>,
    set_police_ignore_player: Option<usize>,
    get_vehicle_ped_is_using: Option<usize>,
    set_vehicle_strong: Option<usize>,
    set_vehicle_tyres_can_burst: Option<usize>,
    set_vehicle_can_be_targetted: Option<usize>,
    set_vehicle_body_health: Option<usize>,
    set_vehicle_engine_health: Option<usize>,
    set_ped_money: Option<usize>,
    get_ped_money: Option<usize>,
    set_entity_visible: Option<usize>,
    set_ped_can_ragdoll: Option<usize>,
    set_ped_move_rate_override: Option<usize>,
    set_everyone_ignore_player: Option<usize>,
    set_max_wanted_level: Option<usize>,
    set_ped_accuracy: Option<usize>,
    clear_ped_blood_damage: Option<usize>,
    restore_ped_stamina: Option<usize>,
    get_ped_max_stamina: Option<usize>,
    set_entity_collision: Option<usize>,
    set_vehicle_on_ground_properly: Option<usize>,
    set_vehicle_forward_speed: Option<usize>,
    modify_vehicle_top_speed: Option<usize>,
    set_vehicle_engine_on: Option<usize>,
    set_vehicle_doors_locked: Option<usize>,
    set_vehicle_lights: Option<usize>,
    set_vehicle_fullbeam: Option<usize>,
    set_vehicle_indicator_lights: Option<usize>,
    set_vehicle_dirt_level: Option<usize>,
    set_vehicle_alarm: Option<usize>,
    set_vehicle_undriveable: Option<usize>,
    set_ped_can_be_knocked_off_vehicle: Option<usize>,
    set_ped_into_vehicle: Option<usize>,
    get_closest_vehicle: Option<usize>,
    set_gravity_level: Option<usize>,
    set_time_scale: Option<usize>,
    set_stunt_jumps_can_trigger: Option<usize>,
    clear_area: Option<usize>,
    add_explosion: Option<usize>,
    set_ped_density: Option<usize>,
    set_ambient_ped_density: Option<usize>,
    set_scenario_ped_density: Option<usize>,
    get_waypoint_coords: Option<usize>,
    set_ped_infinite_ammo_clip: Option<usize>,
    stat_id_get_int: Option<usize>,
    stat_id_is_valid: Option<usize>,
    get_inventory_id: Option<usize>,
    inventory_item_count: Option<usize>,
    inventory_get_item: Option<usize>,
    inventory_item_data: Option<usize>,
    inventory_item_child: Option<usize>,
    set_entity_velocity: Option<usize>,
    set_current_ped_weapon: Option<usize>,
}

#[cfg(windows)]
impl Natives {
    /// How many were found, for the start summary.
    fn found(&self) -> usize {
        [
            self.player_ped_id,
            self.get_entity_coords,
            self.set_entity_coords,
            self.clear_player_wanted_level,
            self.set_entity_invincible,
            self.set_entity_can_be_damaged,
            self.get_entity_max_health,
            self.set_entity_health,
            self.set_police_ignore_player,
            self.get_vehicle_ped_is_using,
            self.set_vehicle_strong,
            self.set_vehicle_tyres_can_burst,
            self.set_vehicle_can_be_targetted,
            self.set_vehicle_body_health,
            self.set_vehicle_engine_health,
            self.set_ped_money,
            self.get_ped_money,
            self.set_entity_visible,
            self.set_ped_can_ragdoll,
            self.set_ped_move_rate_override,
            self.set_everyone_ignore_player,
            self.set_max_wanted_level,
            self.set_ped_accuracy,
            self.clear_ped_blood_damage,
            self.restore_ped_stamina,
            self.get_ped_max_stamina,
            self.set_entity_collision,
            self.set_vehicle_on_ground_properly,
            self.set_vehicle_forward_speed,
            self.modify_vehicle_top_speed,
            self.set_vehicle_engine_on,
            self.set_vehicle_doors_locked,
            self.set_vehicle_lights,
            self.set_vehicle_fullbeam,
            self.set_vehicle_indicator_lights,
            self.set_vehicle_dirt_level,
            self.set_vehicle_alarm,
            self.set_vehicle_undriveable,
            self.set_ped_can_be_knocked_off_vehicle,
            self.set_ped_into_vehicle,
            self.get_closest_vehicle,
            self.set_gravity_level,
            self.set_time_scale,
            self.set_stunt_jumps_can_trigger,
            self.clear_area,
            self.add_explosion,
            self.set_ped_density,
            self.set_ambient_ped_density,
            self.set_scenario_ped_density,
            self.get_waypoint_coords,
            self.set_ped_infinite_ammo_clip,
            self.stat_id_get_int,
            self.stat_id_is_valid,
            self.get_inventory_id,
            self.inventory_item_count,
            self.inventory_get_item,
            self.inventory_item_data,
            self.inventory_item_child,
            self.set_entity_velocity,
            self.set_current_ped_weapon,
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
    let wanted: [u64; 60] = [
        NATIVE_PLAYER_PED_ID,
        NATIVE_GET_ENTITY_COORDS,
        NATIVE_SET_ENTITY_COORDS,
        NATIVE_CLEAR_PLAYER_WANTED_LEVEL,
        NATIVE_SET_ENTITY_INVINCIBLE,
        NATIVE_SET_ENTITY_CAN_BE_DAMAGED,
        NATIVE_GET_ENTITY_MAX_HEALTH,
        NATIVE_SET_ENTITY_HEALTH,
        NATIVE_SET_POLICE_IGNORE_PLAYER,
        NATIVE_GET_VEHICLE_PED_IS_USING,
        NATIVE_SET_VEHICLE_STRONG,
        NATIVE_SET_VEHICLE_TYRES_CAN_BURST,
        NATIVE_SET_VEHICLE_CAN_BE_TARGETTED,
        NATIVE_SET_VEHICLE_BODY_HEALTH,
        NATIVE_SET_VEHICLE_ENGINE_HEALTH,
        NATIVE_SET_PED_MONEY,
        NATIVE_GET_PED_MONEY,
        NATIVE_SET_ENTITY_VISIBLE,
        NATIVE_SET_PED_CAN_RAGDOLL,
        NATIVE_SET_PED_MOVE_RATE_OVERRIDE,
        NATIVE_SET_EVERYONE_IGNORE_PLAYER,
        NATIVE_SET_MAX_WANTED_LEVEL,
        NATIVE_SET_PED_ACCURACY,
        NATIVE_CLEAR_PED_BLOOD_DAMAGE,
        NATIVE_RESTORE_PED_STAMINA,
        NATIVE_GET_PED_MAX_STAMINA,
        NATIVE_SET_ENTITY_COLLISION,
        NATIVE_SET_VEHICLE_ON_GROUND_PROPERLY,
        NATIVE_SET_VEHICLE_FORWARD_SPEED,
        NATIVE_MODIFY_VEHICLE_TOP_SPEED,
        NATIVE_SET_VEHICLE_ENGINE_ON,
        NATIVE_SET_VEHICLE_DOORS_LOCKED,
        NATIVE_SET_VEHICLE_LIGHTS,
        NATIVE_SET_VEHICLE_FULLBEAM,
        NATIVE_SET_VEHICLE_INDICATOR_LIGHTS,
        NATIVE_SET_VEHICLE_DIRT_LEVEL,
        NATIVE_SET_VEHICLE_ALARM,
        NATIVE_SET_VEHICLE_UNDRIVEABLE,
        NATIVE_SET_PED_CAN_BE_KNOCKED_OFF_VEHICLE,
        NATIVE_SET_PED_INTO_VEHICLE,
        NATIVE_GET_CLOSEST_VEHICLE,
        NATIVE_SET_GRAVITY_LEVEL,
        NATIVE_SET_TIME_SCALE,
        NATIVE_SET_STUNT_JUMPS_CAN_TRIGGER,
        NATIVE_CLEAR_AREA,
        NATIVE_ADD_EXPLOSION,
        NATIVE_SET_PED_DENSITY,
        NATIVE_SET_AMBIENT_PED_DENSITY,
        NATIVE_SET_SCENARIO_PED_DENSITY,
        NATIVE_GET_WAYPOINT_COORDS,
        NATIVE_SET_PED_INFINITE_AMMO_CLIP,
        NATIVE_STAT_ID_GET_INT,
        NATIVE_STAT_ID_IS_VALID,
        NATIVE_GET_INVENTORY_ID,
        NATIVE_INVENTORY_ITEM_COUNT,
        NATIVE_INVENTORY_GET_ITEM,
        NATIVE_INVENTORY_ITEM_DATA,
        NATIVE_INVENTORY_ITEM_CHILD,
        NATIVE_SET_ENTITY_VELOCITY,
        NATIVE_SET_CURRENT_PED_WEAPON,
    ];
    let mut found: [Option<usize>; 60] = [None; 60];
    let mut counts = [0usize; 60];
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
        &mut out.set_entity_invincible,
        &mut out.set_entity_can_be_damaged,
        &mut out.get_entity_max_health,
        &mut out.set_entity_health,
        &mut out.set_police_ignore_player,
        &mut out.get_vehicle_ped_is_using,
        &mut out.set_vehicle_strong,
        &mut out.set_vehicle_tyres_can_burst,
        &mut out.set_vehicle_can_be_targetted,
        &mut out.set_vehicle_body_health,
        &mut out.set_vehicle_engine_health,
        &mut out.set_ped_money,
        &mut out.get_ped_money,
        &mut out.set_entity_visible,
        &mut out.set_ped_can_ragdoll,
        &mut out.set_ped_move_rate_override,
        &mut out.set_everyone_ignore_player,
        &mut out.set_max_wanted_level,
        &mut out.set_ped_accuracy,
        &mut out.clear_ped_blood_damage,
        &mut out.restore_ped_stamina,
        &mut out.get_ped_max_stamina,
        &mut out.set_entity_collision,
        &mut out.set_vehicle_on_ground_properly,
        &mut out.set_vehicle_forward_speed,
        &mut out.modify_vehicle_top_speed,
        &mut out.set_vehicle_engine_on,
        &mut out.set_vehicle_doors_locked,
        &mut out.set_vehicle_lights,
        &mut out.set_vehicle_fullbeam,
        &mut out.set_vehicle_indicator_lights,
        &mut out.set_vehicle_dirt_level,
        &mut out.set_vehicle_alarm,
        &mut out.set_vehicle_undriveable,
        &mut out.set_ped_can_be_knocked_off_vehicle,
        &mut out.set_ped_into_vehicle,
        &mut out.get_closest_vehicle,
        &mut out.set_gravity_level,
        &mut out.set_time_scale,
        &mut out.set_stunt_jumps_can_trigger,
        &mut out.clear_area,
        &mut out.add_explosion,
        &mut out.set_ped_density,
        &mut out.set_ambient_ped_density,
        &mut out.set_scenario_ped_density,
        &mut out.get_waypoint_coords,
        &mut out.set_ped_infinite_ammo_clip,
        &mut out.stat_id_get_int,
        &mut out.stat_id_is_valid,
        &mut out.get_inventory_id,
        &mut out.inventory_item_count,
        &mut out.inventory_get_item,
        &mut out.inventory_item_data,
        &mut out.inventory_item_child,
        &mut out.set_entity_velocity,
        &mut out.set_current_ped_weapon,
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
/// The cash last set or read; `u32::MAX` is "not known yet".
#[cfg(windows)]
static LAST_CASH: AtomicU32 = AtomicU32::new(u32::MAX);
#[cfg(windows)]
static FLIGHT_INPUT: AtomicU32 = AtomicU32::new(0);

/// The switches held down by the menu.
#[cfg(windows)]
#[derive(Clone, Copy)]
struct Held {
    invincible: bool,
    police_ignore: bool,
    vehicle_invincible: bool,
    no_tracking: bool,
    tyres: bool,
    invisible: bool,
    no_ragdoll: bool,
    ignore_everyone: bool,
    no_collision: bool,
    flight: bool,
    stamina: bool,
    seatbelt: bool,
    infinite_clip: bool,
    engine_on: bool,
    doors_locked: bool,
    lights_on: bool,
    full_beam: bool,
    hazards: bool,
    alarm: bool,
    undriveable: bool,
    stunt_jumps: bool,
}

#[cfg(windows)]
static HELD: Mutex<Held> = Mutex::new(Held {
    invincible: false,
    police_ignore: false,
    vehicle_invincible: false,
    no_tracking: false,
    tyres: false,
    invisible: false,
    no_ragdoll: false,
    ignore_everyone: false,
    no_collision: false,
    flight: false,
    stamina: false,
    seatbelt: false,
    infinite_clip: false,
    engine_on: false,
    doors_locked: false,
    lights_on: false,
    full_beam: false,
    hazards: false,
    alarm: false,
    undriveable: false,
    stunt_jumps: false,
});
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

#[cfg(windows)]
fn set_entity_velocity(natives: &Natives, entity: (u64, u64), velocity: (f32, f32, f32)) -> bool {
    let (x, y, z) = velocity;
    let packed = u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32);
    // SAFETY: the handler was found by hash; the entity reference and the
    // velocity vector are its arguments, and the call runs on the title thread.
    unsafe {
        invoke(
            natives.set_entity_velocity,
            &[entity.0, entity.1, packed, bits(z)],
        )
    }
    .is_some()
}

/// Whether an entity reference the game gave is a real one (a zero GUID is
/// not).
#[cfg(windows)]
fn entity_present((r0, r1): (u64, u64)) -> bool {
    r0 | r1 != 0
}

/// The car the player is in, as a native reference, or `None` when they are
/// not in one.
#[cfg(windows)]
fn vehicle_ref(natives: Option<&Natives>) -> Option<(u64, u64)> {
    let handler = natives?.get_vehicle_ped_is_using?;
    let (p0, p1) = ped_ref(natives)?;
    let mut ret = [0u64; 4];
    // SAFETY: the handler was found by hash; the ped reference and the `0`
    // are its arguments, and the vehicle comes back in our slots.
    unsafe { call_native(handler, &[p0, p1, 0], &mut ret) };
    let vehicle = (ret[0], ret[1]);
    entity_present(vehicle).then_some(vehicle)
}

/// The map waypoint's world position, or `None` when none is set.
#[cfg(windows)]
fn waypoint(natives: &Natives) -> Option<(f32, f32, f32)> {
    // SAFETY: the handler was found by hash; it takes no arguments.
    let ret = unsafe { invoke(natives.get_waypoint_coords, &[]) }?;
    let point = (
        f32::from_bits(ret[0] as u32),
        f32::from_bits((ret[0] >> 32) as u32),
        f32::from_bits(ret[1] as u32),
    );
    (point != (0.0, 0.0, 0.0)).then_some(point)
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

/// Calls a native found by hash with the given arguments, and gives its
/// return slots, or `None` when the native is missing.
#[cfg(windows)]
unsafe fn invoke(handler: Option<usize>, args: &[u64]) -> Option<[u64; 4]> {
    let handler = handler?;
    let mut ret = [0u64; 4];
    // SAFETY: the caller gives a handler found by hash and arguments it
    // vouches for; the call runs on the title's thread.
    unsafe { call_native(handler, args, &mut ret) };
    Some(ret)
}

/// A float as a native argument.
#[cfg(windows)]
fn bits(value: f32) -> u64 {
    u64::from(value.to_bits())
}

/// Any entity's position, from its native reference.
#[cfg(windows)]
fn entity_position(natives: Option<&Natives>, (e0, e1): (u64, u64)) -> Option<(f32, f32, f32)> {
    let handler = natives?.get_entity_coords?;
    // SAFETY: the reference is the game's own, the `1` the "alive" flag, and
    // the call runs on the title's thread.
    let ret = unsafe { invoke(Some(handler), &[e0, e1, 1]) }?;
    let x = f32::from_bits(ret[0] as u32);
    let y = f32::from_bits((ret[0] >> 32) as u32);
    let z = f32::from_bits(ret[1] as u32);
    Some((x, y, z))
}

/// Moves the player to a point, and says whether the native was there.
#[cfg(windows)]
fn teleport_to(natives: Option<&Natives>, x: f32, y: f32, z: f32) -> bool {
    let Some(handler) = natives.and_then(|n| n.set_entity_coords) else {
        return false;
    };
    let Some((r0, r1)) = ped_ref(natives) else {
        return false;
    };
    let args = [
        r0,
        r1,
        u64::from(f32::to_bits(x)) | (u64::from(f32::to_bits(y)) << 32),
        bits(z),
        0,
        0,
        0,
        1,
        0,
    ];
    // SAFETY: the handler was found by hash; the arguments are the player's
    // reference and the coordinates.
    unsafe { invoke(Some(handler), &args) }.is_some()
}

/// Whether a stat id exists in this save.
#[cfg(windows)]
fn stat_valid(natives: &Natives, base: u32, perm: u32) -> bool {
    let Some(handler) = natives.stat_id_is_valid else {
        return false;
    };
    let id = StatId {
        base: u64::from(base),
        perm: u64::from(perm),
    };
    let ptr = std::ptr::addr_of!(id) as u64;
    // SAFETY: the handler was found by hash; the pointer is our own live
    // `StatId`, and the call runs on the title's thread.
    unsafe { invoke(Some(handler), &[ptr]) }.is_some_and(|ret| ret[0] != 0)
}

/// A stat's current value, or `None` when the stat is missing or unreadable.
#[cfg(windows)]
fn stat_int(natives: &Natives, base: u32, perm: u32) -> Option<i32> {
    let handler = natives.stat_id_get_int?;
    let id = StatId {
        base: u64::from(base),
        perm: u64::from(perm),
    };
    let ptr = std::ptr::addr_of!(id) as u64;
    let mut out: i32 = 0;
    let out_ptr = std::ptr::addr_of_mut!(out) as u64;
    // SAFETY: the handler was found by hash; both pointers are our own live
    // locals, and the call runs on the title's thread.
    let ret = unsafe { invoke(Some(handler), &[ptr, out_ptr]) }?;
    (ret[0] != 0).then_some(out)
}

/// The money stat that answers in this save: its base, permutation and value.
/// Every combination is logged once, so a miss leaves evidence in the log.
#[cfg(windows)]
fn cash_stat(natives: &Natives) -> Option<(u32, u32, i32)> {
    for base in [STAT_MONEY_COMBINED, STAT_MONEY_POCKET, STAT_MONEY_BANK] {
        for perm in STAT_PERMS {
            let valid = stat_valid(natives, base, perm);
            let value = valid.then(|| stat_int(natives, base, perm)).flatten();
            if valid {
                crate::hooks::log_line(&format!(
                    "stat probe {base:#010x} perm {perm:#010x}: valid, value {value:?}"
                ));
            }
            if let Some(value) = value {
                return Some((base, perm, value));
            }
        }
    }
    crate::hooks::log_line("stat probe: none of the money stats answered");
    None
}

#[cfg(windows)]
fn combined_cash_stats(natives: &Natives) -> Vec<(u32, i32)> {
    STAT_PERMS
        .into_iter()
        .filter_map(|perm| {
            stat_valid(natives, STAT_MONEY_COMBINED, perm)
                .then(|| stat_int(natives, STAT_MONEY_COMBINED, perm))
                .flatten()
                .map(|value| (perm, value))
        })
        .collect()
}

fn exact_cash_stat_increase(
    before: &[(u32, i32)],
    after: &[(u32, i32)],
    amount: u32,
) -> Option<(u32, i32)> {
    if before.len() != after.len() {
        return None;
    }
    let mut changed = None;
    for (&(before_perm, before_value), &(after_perm, after_value)) in before.iter().zip(after) {
        if before_perm != after_perm {
            return None;
        }
        if before_value == after_value {
            continue;
        }
        if checked_cash_target(before_value, amount) != Some(after_value) || changed.is_some() {
            return None;
        }
        changed = Some((after_perm, after_value));
    }
    changed
}

#[cfg(windows)]
fn ped_money(natives: &Natives, (p0, p1): (u64, u64)) -> Option<i32> {
    let ret = unsafe { invoke(natives.get_ped_money, &[p0, p1]) }?;
    let amount = ret[0] as i32;
    (amount >= 0).then_some(amount)
}

#[cfg(windows)]
fn write_ped_money(natives: &Natives, (p0, p1): (u64, u64), amount: i32) -> bool {
    let Some(handler) = natives.set_ped_money else {
        return false;
    };
    let mut ret = [0u64; 4];
    // SAFETY: the handler was found by hash; the player reference and
    // nonnegative amount are the native's arguments.
    unsafe { call_native(handler, &[p0, p1, u64::from(amount as u32)], &mut ret) };
    true
}

#[cfg(windows)]
fn rollback_ped_money(
    natives: &Natives,
    ped: (u64, u64),
    original_ped: i32,
    original_stats: &[(u32, i32)],
) -> bool {
    write_ped_money(natives, ped, original_ped)
        && ped_money(natives, ped) == Some(original_ped)
        && combined_cash_stats(natives) == original_stats
}

#[cfg(windows)]
fn increase_spendable_cash(natives: Option<&Natives>, amount: u32) -> String {
    if !valid_cash_increase(amount) {
        return "INVALID CASH INCREASE".to_owned();
    }
    let Some(natives) = natives else {
        return "NATIVES NOT FOUND".to_owned();
    };
    let Some(ped) = ped_ref(Some(natives)) else {
        return "NO PLAYER YET".to_owned();
    };
    if natives.set_ped_money.is_none() || natives.get_ped_money.is_none() {
        return "PED MONEY NATIVES NOT FOUND".to_owned();
    }
    let before_stats = combined_cash_stats(natives);
    if before_stats.is_empty() {
        return "COMBINED BALANCE NOT FOUND".to_owned();
    }
    if !before_stats
        .iter()
        .any(|(_, value)| checked_cash_target(*value, amount).is_some())
    {
        return "COMBINED BALANCE OUT OF RANGE".to_owned();
    }
    let Some(ped_before) = ped_money(natives, ped) else {
        return "PED CASH READ FAILED".to_owned();
    };
    let Some(ped_after) = checked_cash_target(ped_before, amount) else {
        return "PED CASH OUT OF RANGE".to_owned();
    };
    if !write_ped_money(natives, ped, ped_after) {
        return "PED MONEY SETTER NOT FOUND".to_owned();
    }
    if ped_money(natives, ped) != Some(ped_after) {
        if rollback_ped_money(natives, ped, ped_before, &before_stats) {
            return "CASH WRITE DID NOT VERIFY; ROLLED BACK".to_owned();
        }
        return "CASH ROLLBACK FAILED; CHECK BALANCE".to_owned();
    }
    let after_stats = combined_cash_stats(natives);
    if let Some((_, total_after)) = exact_cash_stat_increase(&before_stats, &after_stats, amount) {
        LAST_CASH.store(total_after as u32, Ordering::Relaxed);
        crate::hooks::log_line(&format!(
            "cash increase verified: +{amount}, combined stat {total_after}"
        ));
        return format!("CASH +${amount} (TOTAL ${total_after})");
    }
    if rollback_ped_money(natives, ped, ped_before, &before_stats) {
        crate::hooks::log_line(&format!(
            "cash increase did not change exactly one combined stat by {amount}; rolled back"
        ));
        return "WALLET/BANK NOT UPDATED; ROLLED BACK".to_owned();
    }
    crate::hooks::log_line("cash increase rollback did not verify; check balance");
    "CASH ROLLBACK FAILED; CHECK BALANCE".to_owned()
}

/// Whether `len` bytes at `at` are committed, readable memory, so the probe
/// can dump a pointer the game returned without risking a fault.
#[cfg(windows)]
fn readable(at: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    if at < 0x1_0000 || len == 0 {
        return false;
    }
    let end = match at.checked_add(len) {
        Some(end) => end,
        None => return false,
    };
    let mut cursor = at;
    while cursor < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: plain query; the buffer is ours and correctly sized.
        let asked = unsafe {
            VirtualQuery(
                cursor as *const std::ffi::c_void,
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if asked == 0 || info.State != MEM_COMMIT {
            return false;
        }
        let protect = info.Protect as u32;
        if protect & PAGE_NOACCESS != 0 || protect & PAGE_GUARD != 0 {
            return false;
        }
        let region_end = cursor.saturating_add(info.RegionSize);
        if region_end <= cursor {
            return false;
        }
        cursor = region_end.min(end);
    }
    true
}

/// A short hex dump for the log, `count` bytes at `at`.
#[cfg(windows)]
fn hex_dump(at: usize, count: usize) -> String {
    if !readable(at, count) {
        return "<unreadable>".to_owned();
    }
    // SAFETY: `readable` checked that the whole range is committed and
    // readable; it stays mapped for the duration of this copy.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, count) };
    let mut out = String::with_capacity(count * 3);
    for (i, byte) in bytes.iter().enumerate() {
        if i % 16 == 0 && i != 0 {
            out.push(' ');
        }
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A stat base's name, for the footer and the log.
#[cfg(windows)]
fn stat_label(base: u32) -> &'static str {
    match base {
        STAT_MONEY_POCKET => "pocket",
        STAT_MONEY_BANK => "bank",
        STAT_MONEY_COMBINED => "combined",
        _ => "unknown",
    }
}

/// Moves any entity to a point, and says whether the native was there.
#[cfg(windows)]
fn teleport_entity(natives: &Natives, (e0, e1): (u64, u64), x: f32, y: f32, z: f32) -> bool {
    let Some(handler) = natives.set_entity_coords else {
        return false;
    };
    let args = [
        e0,
        e1,
        u64::from(f32::to_bits(x)) | (u64::from(f32::to_bits(y)) << 32),
        bits(z),
        0,
        0,
        0,
        1,
        0,
    ];
    // SAFETY: the handler was found by hash; the reference and coordinates
    // are its arguments, and the call runs on the title's thread.
    unsafe { invoke(Some(handler), &args) }.is_some()
}

/// The closest vehicle to a point within `radius` metres, or `None`.
#[cfg(windows)]
fn closest_vehicle(natives: &Natives, x: f32, y: f32, z: f32, radius: f32) -> Option<(u64, u64)> {
    let handler = natives.get_closest_vehicle?;
    let args = [
        u64::from(f32::to_bits(x)) | (u64::from(f32::to_bits(y)) << 32),
        bits(z),
        bits(radius),
        0,
        1,
    ];
    // SAFETY: the handler was found by hash; the point, the radius and the
    // "any model" flag are its arguments.
    let ret = unsafe { invoke(Some(handler), &args) }?;
    let vehicle = (ret[0], ret[1]);
    entity_present(vehicle).then_some(vehicle)
}

/// Turns every held switch off, without queueing anything.
#[cfg(windows)]
fn clear_holds() {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.invincible = false;
    held.police_ignore = false;
    held.vehicle_invincible = false;
    held.no_tracking = false;
    held.tyres = false;
    held.invisible = false;
    held.no_ragdoll = false;
    held.ignore_everyone = false;
    held.no_collision = false;
    held.flight = false;
    FLIGHT_INPUT.store(0, Ordering::Relaxed);
    held.stamina = false;
    held.seatbelt = false;
    held.infinite_clip = false;
    held.engine_on = false;
    held.doors_locked = false;
    held.lights_on = false;
    held.full_beam = false;
    held.hazards = false;
    held.alarm = false;
    held.undriveable = false;
    held.stunt_jumps = false;
    NEVER_WANTED.store(false, Ordering::Relaxed);
}

/// The held switches the "fun" preset turns on.
#[cfg(windows)]
fn enable_fun_holds() {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.invincible = true;
    held.infinite_clip = true;
    held.seatbelt = true;
    held.stamina = true;
    held.no_ragdoll = true;
    held.stunt_jumps = true;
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
                if let Some(clear) = natives.and_then(|n| n.clear_player_wanted_level)
                    && let Some((r0, r1)) = ped_ref(natives)
                {
                    let mut ret = [0u64; 4];
                    // SAFETY: the clear native, found by hash; the ped
                    // reference is its argument, the slots ours.
                    unsafe { call_native(clear, &[r0, r1], &mut ret) };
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
        Action::SetInvincible(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let Some(invincible) = natives.set_entity_invincible else {
                return "INVINCIBLE NOT FOUND".to_owned();
            };
            let mut ret = [0u64; 4];
            // SAFETY: the handler was found by hash and runs on the title's thread.
            unsafe { call_native(invincible, &[p0, p1, u64::from(on)], &mut ret) };
            if let Some(damaged) = natives.set_entity_can_be_damaged {
                // SAFETY: the matching damage switch of the same entity.
                unsafe { call_native(damaged, &[p0, p1, u64::from(!on)], &mut ret) };
            }
            if on {
                "HEALTH: NEVER DIES".to_owned()
            } else {
                "HEALTH: NORMAL".to_owned()
            }
        }
        Action::RefillHealth => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let Some(health) = natives.set_entity_health else {
                return "REFILL NOT FOUND".to_owned();
            };
            let mut ret = [0u64; 4];
            let max = natives.get_entity_max_health.map_or(200, |handler| {
                // SAFETY: the handler was found by hash; the entity reference
                // and the `0` are its arguments.
                unsafe { call_native(handler, &[p0, p1, 0], &mut ret) };
                let max = ret[0] as i32;
                if max > 0 { max } else { 200 }
            });
            // SAFETY: the handler was found by hash; the reference, the
            // maximum, a null killer and two flags are its arguments.
            unsafe { call_native(health, &[p0, p1, max as u64, 0, 0, 0, 0], &mut ret) };
            format!("HEALTH FULL ({max})")
        }
        Action::SetPoliceIgnore(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let Some(handler) = natives.set_police_ignore_player else {
                return "POLICE SWITCH NOT FOUND".to_owned();
            };
            let mut ret = [0u64; 4];
            // SAFETY: the handler was found by hash and runs on the title's thread.
            unsafe { call_native(handler, &[p0, p1, u64::from(on)], &mut ret) };
            if on {
                "POLICE IGNORE YOU".to_owned()
            } else {
                "POLICE WATCH YOU".to_owned()
            }
        }
        Action::SetVehicleInvincible(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            let Some(invincible) = natives.set_entity_invincible else {
                return "INVINCIBLE NOT FOUND".to_owned();
            };
            let mut ret = [0u64; 4];
            // SAFETY: the handler was found by hash and runs on the title's thread.
            unsafe { call_native(invincible, &[v0, v1, u64::from(on)], &mut ret) };
            if let Some(strong) = natives.set_vehicle_strong {
                // SAFETY: the same vehicle, its damage switch.
                unsafe { call_native(strong, &[v0, v1, u64::from(on)], &mut ret) };
            }
            if on {
                "CAR: INDESTRUCTIBLE".to_owned()
            } else {
                "CAR: DAMAGE ON".to_owned()
            }
        }
        Action::SetVehicleNoTracking(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            let Some(handler) = natives.set_vehicle_can_be_targetted else {
                return "TRACKING SWITCH NOT FOUND".to_owned();
            };
            let mut ret = [0u64; 4];
            // SAFETY: the handler was found by hash; the same vehicle and the
            // "can be tracked" flag are its arguments.
            unsafe { call_native(handler, &[v0, v1, u64::from(!on)], &mut ret) };
            if on {
                "CAR: NO TRACKING".to_owned()
            } else {
                "CAR: TRACKABLE".to_owned()
            }
        }
        Action::SetVehicleTyres(no_burst) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            let Some(handler) = natives.set_vehicle_tyres_can_burst else {
                return "TYRES SWITCH NOT FOUND".to_owned();
            };
            let mut ret = [0u64; 4];
            // SAFETY: the handler was found by hash; the same vehicle and the
            // "tyres can burst" flag are its arguments.
            unsafe { call_native(handler, &[v0, v1, u64::from(!no_burst)], &mut ret) };
            if no_burst {
                "TYRES: NEVER BURST".to_owned()
            } else {
                "TYRES: NORMAL".to_owned()
            }
        }
        Action::RepairVehicle => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            let mut ret = [0u64; 4];
            let mut repaired = false;
            if let Some(handler) = natives.set_vehicle_body_health {
                // SAFETY: the handler was found by hash; the vehicle and a
                // full body health are its arguments.
                unsafe { call_native(handler, &[v0, v1, u64::from(1000f32.to_bits())], &mut ret) };
                repaired = true;
            }
            if let Some(handler) = natives.set_vehicle_engine_health {
                // SAFETY: as above, for the engine.
                unsafe { call_native(handler, &[v0, v1, u64::from(1000f32.to_bits())], &mut ret) };
                repaired = true;
            }
            if repaired {
                "VEHICLE REPAIRED".to_owned()
            } else {
                "REPAIR NOT FOUND".to_owned()
            }
        }
        Action::IncreaseMoney(amount) => increase_spendable_cash(natives, amount),
        Action::ProbeCash => {
            LAST_CASH.store(u32::MAX, Ordering::Relaxed);
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let Some(get_inv) = natives.get_inventory_id else {
                return "INVENTORY NATIVE NOT FOUND".to_owned();
            };
            // SAFETY: the handler was found by hash; the ped reference is its
            // argument, and the call runs on the title's thread.
            let Some(ret) = (unsafe { invoke(Some(get_inv), &[p0, p1]) }) else {
                return "INVENTORY READ FAILED".to_owned();
            };
            let inv = match inventory_id_result(ret[0]) {
                InventoryIdResult::Ready(inv) => inv,
                InventoryIdResult::NotReady => {
                    crate::hooks::log_line(&format!(
                        "inventory probe: no inventory id (ret {ret:?})"
                    ));
                    return "INVENTORY NOT READY".to_owned();
                }
                InventoryIdResult::Invalid(code) => {
                    let code = code as u32;
                    crate::hooks::log_line(&format!(
                        "inventory probe: invalid inventory result {code:#010x} (ret {ret:?})"
                    ));
                    return format!("INVALID INVENTORY RESULT {code:#010x}");
                }
            };
            let cash = u64::from(joaat(b"currency_cash"));
            crate::hooks::log_line(&format!(
                "inventory probe: inventory {inv}, currency_cash {cash:#x}, ret {ret:?}"
            ));
            if let Some(count) = natives.inventory_item_count {
                for owned in [0u64, 1] {
                    // SAFETY: the handler was found by hash; its inventory, item
                    // id and "owned" flag are its arguments.
                    let counted = unsafe { invoke(Some(count), &[inv as u64, cash, owned]) };
                    crate::hooks::log_line(&format!(
                        "inventory probe: currency_cash rows (owned={owned}): {:?}",
                        counted.map(|r| r[0])
                    ));
                }
            }
            if let Some(data) = natives.inventory_item_data {
                for index in 0..16u64 {
                    // SAFETY: the handler was found by hash; the inventory and
                    // the row index are its arguments.
                    let Some(record) = (unsafe { invoke(Some(data), &[inv as u64, index]) }) else {
                        break;
                    };
                    let at = record[0] as usize;
                    crate::hooks::log_line(&format!(
                        "inventory probe: row {index} record {record:?} bytes {}",
                        hex_dump(at, 128)
                    ));
                }
            }
            if let Some(get_item) = natives.inventory_get_item {
                let mut out1 = [0u64; 64];
                let mut out2 = [0u64; 64];
                let a1 = out1.as_mut_ptr() as u64;
                let a2 = out2.as_mut_ptr() as u64;
                // SAFETY: the handler was found by hash; the two out buffers
                // are our own live locals, large enough for 64 cells each.
                let read = unsafe { invoke(Some(get_item), &[inv as u64, a1, a2, 0]) };
                crate::hooks::log_line(&format!(
                    "inventory probe: get item ret {:?} out1 {:?} out2 {:?}",
                    read.map(|r| r[0]),
                    out1,
                    out2
                ));
            }
            if let Some(child) = natives.inventory_item_child {
                for index in 0..8u64 {
                    let mut out = [0u64; 64];
                    let ptr = out.as_mut_ptr() as u64;
                    // SAFETY: the handler was found by hash; the out buffer is
                    // ours and large enough for 64 cells.
                    let read =
                        unsafe { invoke(Some(child), &[inv as u64, 0, index as i32 as u64, ptr]) };
                    crate::hooks::log_line(&format!(
                        "inventory probe: child {index} ret {:?} out {:?}",
                        read.map(|r| r[0]),
                        out
                    ));
                }
            }
            match cash_stat(natives) {
                Some((STAT_MONEY_COMBINED, perm, value)) => {
                    LAST_CASH.store(value as u32, Ordering::Relaxed);
                    crate::hooks::log_line(&format!(
                        "inventory probe: stat {} perm {perm:#x} reads {value}",
                        stat_label(STAT_MONEY_COMBINED)
                    ));
                    format!("CASH PROBE LOGGED (inv {inv}, total {value})")
                }
                Some((base, perm, value)) => {
                    crate::hooks::log_line(&format!(
                        "inventory probe: stat {} perm {perm:#x} reads {value}; no combined stat",
                        stat_label(base)
                    ));
                    format!(
                        "CASH PROBE LOGGED (inv {inv}, {} stat only)",
                        stat_label(base)
                    )
                }
                None => format!("CASH PROBE LOGGED (inv {inv}, no stat)"),
            }
        }
        Action::CheatProbe(n) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let before = vehicle_ref(Some(natives));
            let before_pos = world_position(Some(natives));
            let dispatch: CheatDispatch = unsafe {
                // SAFETY: the dispatcher, found by pattern; its shape is a
                // pointer to the cheat number.
                std::mem::transmute(places.cheat_dispatch)
            };
            // SAFETY: the dispatcher is the title's own cheat entry; `n` is a
            // `u32` on our stack, and the call runs on the title's thread.
            unsafe { dispatch(&n) };
            let after = vehicle_ref(Some(natives));
            let after_pos = world_position(Some(natives));
            let changed = before != after;
            crate::hooks::log_line(&format!(
                "cheat probe {n}: car {before:?} -> {after:?}, pos {before_pos:?} -> {after_pos:?}"
            ));
            if changed {
                format!("CHEAT {n}: VEHICLE CHANGED")
            } else {
                format!("CHEAT {n}: NO CHANGE")
            }
        }
        Action::SetInvisible(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            // SAFETY: the handler was found by hash; visible is the inverse
            // of "invisible".
            let Some(_) =
                (unsafe { invoke(natives.set_entity_visible, &[p0, p1, u64::from(!on)]) })
            else {
                return "VISIBILITY NOT FOUND".to_owned();
            };
            if on {
                "INVISIBLE".to_owned()
            } else {
                "VISIBLE".to_owned()
            }
        }
        Action::SetNoRagdoll(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            // SAFETY: the handler was found by hash; "can ragdoll" is the
            // inverse of "no ragdoll".
            let Some(_) =
                (unsafe { invoke(natives.set_ped_can_ragdoll, &[p0, p1, u64::from(!on)]) })
            else {
                return "RAGDOLL SWITCH NOT FOUND".to_owned();
            };
            if on {
                "NO RAGDOLL".to_owned()
            } else {
                "RAGDOLL ON".to_owned()
            }
        }
        Action::SetIgnored(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            // SAFETY: the handler was found by hash; the ped and the flag are
            // its arguments.
            let Some(_) =
                (unsafe { invoke(natives.set_everyone_ignore_player, &[p0, p1, u64::from(on)]) })
            else {
                return "IGNORE SWITCH NOT FOUND".to_owned();
            };
            if on {
                "EVERYONE IGNORES YOU".to_owned()
            } else {
                "EVERYONE SEES YOU".to_owned()
            }
        }
        Action::SetNoCollision(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            // SAFETY: the handler was found by hash; collision is the inverse
            // of "no collision", then the two extra flags.
            let Some(_) = (unsafe {
                invoke(
                    natives.set_entity_collision,
                    &[p0, p1, u64::from(!on), 0, 0],
                )
            }) else {
                return "COLLISION SWITCH NOT FOUND".to_owned();
            };
            if on {
                "NO COLLISION".to_owned()
            } else {
                "COLLISION ON".to_owned()
            }
        }
        Action::SetMoveRate(rate) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let rate = rate.clamp(1.0, 2.0);
            // SAFETY: the handler was found by hash; the rate is in range.
            let Some(_) =
                (unsafe { invoke(natives.set_ped_move_rate_override, &[p0, p1, bits(rate)]) })
            else {
                return "RUN SPEED NOT FOUND".to_owned();
            };
            format!("RUN SPEED {rate:.1}x")
        }
        Action::SetAccuracy(value) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let value = value.clamp(0, 100);
            // SAFETY: the handler was found by hash; the value is 0-100.
            let Some(_) = (unsafe { invoke(natives.set_ped_accuracy, &[p0, p1, value as u64]) })
            else {
                return "ACCURACY NOT FOUND".to_owned();
            };
            format!("ACCURACY {value}")
        }
        Action::CleanPlayer => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            // SAFETY: the handler was found by hash; the ped is its argument.
            let Some(_) = (unsafe { invoke(natives.clear_ped_blood_damage, &[p0, p1]) }) else {
                return "CLEAN NOT FOUND".to_owned();
            };
            "CLEANED UP".to_owned()
        }
        Action::SetMaxWanted(level) => {
            let level = level.clamp(0, 5);
            let Some(_) = (unsafe {
                invoke(
                    natives.and_then(|n| n.set_max_wanted_level),
                    &[level as u64],
                )
            }) else {
                return "MAX WANTED NOT FOUND".to_owned();
            };
            format!("MAX WANTED {level}")
        }
        Action::RestoreStamina => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let max = unsafe { invoke(natives.get_ped_max_stamina, &[p0, p1, 0]) }
                .map_or(100.0, |ret| f32::from_bits(ret[0] as u32));
            // SAFETY: the handler was found by hash; the ped and the ceiling
            // are its arguments.
            let Some(_) = (unsafe { invoke(natives.restore_ped_stamina, &[p0, p1, bits(max)]) })
            else {
                return "STAMINA NOT FOUND".to_owned();
            };
            "STAMINA FULL".to_owned()
        }
        Action::FlipVehicle => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; the vehicle and the
            // three flags are its arguments.
            let Some(_) =
                (unsafe { invoke(natives.set_vehicle_on_ground_properly, &[v0, v1, 1, 0, 1]) })
            else {
                return "FLIP NOT FOUND".to_owned();
            };
            "CAR UPRIGHTED".to_owned()
        }
        Action::BoostVehicle => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; the vehicle, a forward
            // speed and the instant flag are its arguments.
            let Some(_) =
                (unsafe { invoke(natives.set_vehicle_forward_speed, &[v0, v1, bits(45.0), 1]) })
            else {
                return "SPEED NOT FOUND".to_owned();
            };
            // SAFETY: the top-speed modifier for the same vehicle.
            let _ = unsafe { invoke(natives.modify_vehicle_top_speed, &[v0, v1, bits(120.0)]) };
            "SPEED BOOST".to_owned()
        }
        Action::StopVehicle => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; zero forward speed stops
            // the car.
            let Some(_) = (unsafe { invoke(natives.set_vehicle_forward_speed, &[v0, v1, 0, 1]) })
            else {
                return "SPEED NOT FOUND".to_owned();
            };
            "CAR STOPPED".to_owned()
        }
        Action::SetEngine(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; the flags keep the car
            // from restarting itself.
            let Some(_) = (unsafe {
                invoke(
                    natives.set_vehicle_engine_on,
                    &[v0, v1, u64::from(on), 1, 0],
                )
            }) else {
                return "ENGINE SWITCH NOT FOUND".to_owned();
            };
            if on {
                "ENGINE ON".to_owned()
            } else {
                "ENGINE OFF".to_owned()
            }
        }
        Action::SetDoorsLocked(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; 2 locks, 1 unlocks.
            let Some(_) = (unsafe {
                invoke(
                    natives.set_vehicle_doors_locked,
                    &[v0, v1, if on { 2 } else { 1 }],
                )
            }) else {
                return "DOOR LOCK NOT FOUND".to_owned();
            };
            if on {
                "DOORS LOCKED".to_owned()
            } else {
                "DOORS UNLOCKED".to_owned()
            }
        }
        Action::SetLights(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; 1 on, 0 off.
            let Some(_) = (unsafe { invoke(natives.set_vehicle_lights, &[v0, v1, u64::from(on)]) })
            else {
                return "LIGHTS NOT FOUND".to_owned();
            };
            if on {
                "LIGHTS ON".to_owned()
            } else {
                "LIGHTS OFF".to_owned()
            }
        }
        Action::SetFullBeam(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; the flag is its argument.
            let Some(_) =
                (unsafe { invoke(natives.set_vehicle_fullbeam, &[v0, v1, u64::from(on)]) })
            else {
                return "FULL BEAM NOT FOUND".to_owned();
            };
            if on {
                "FULL BEAM".to_owned()
            } else {
                "BEAM NORMAL".to_owned()
            }
        }
        Action::SetHazards(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; both sides blink.
            let Some(_) = (unsafe {
                invoke(
                    natives.set_vehicle_indicator_lights,
                    &[v0, v1, u64::from(on), u64::from(on)],
                )
            }) else {
                return "HAZARDS NOT FOUND".to_owned();
            };
            if on {
                "HAZARDS ON".to_owned()
            } else {
                "HAZARDS OFF".to_owned()
            }
        }
        Action::CleanVehicle => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; zero dirt is clean.
            let Some(_) = (unsafe { invoke(natives.set_vehicle_dirt_level, &[v0, v1, bits(0.0)]) })
            else {
                return "DIRT NOT FOUND".to_owned();
            };
            "CAR CLEANED".to_owned()
        }
        Action::SetAlarm(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; the flag is its argument.
            let Some(_) = (unsafe { invoke(natives.set_vehicle_alarm, &[v0, v1, u64::from(on)]) })
            else {
                return "ALARM NOT FOUND".to_owned();
            };
            if on {
                "ALARM ON".to_owned()
            } else {
                "ALARM OFF".to_owned()
            }
        }
        Action::SetUndriveable(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((v0, v1)) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            // SAFETY: the handler was found by hash; the flag is its argument.
            let Some(_) =
                (unsafe { invoke(natives.set_vehicle_undriveable, &[v0, v1, u64::from(on)]) })
            else {
                return "UNDRIVEABLE NOT FOUND".to_owned();
            };
            if on {
                "CAR DISABLED".to_owned()
            } else {
                "CAR DRIVEABLE".to_owned()
            }
        }
        Action::SetSeatbelt(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            // The native's flag is "can be knocked off", so it is the
            // opposite of the seatbelt: 1 unbuckled, 0 buckled.
            // SAFETY: the handler was found by hash; the ped reference and
            // the flag are its arguments.
            let Some(_) = (unsafe {
                invoke(
                    natives.set_ped_can_be_knocked_off_vehicle,
                    &[p0, p1, u64::from(!on)],
                )
            }) else {
                return "SEATBELT NOT FOUND".to_owned();
            };
            if on {
                "SEATBELT ON".to_owned()
            } else {
                "SEATBELT OFF".to_owned()
            }
        }
        Action::EnterNearestVehicle => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let Some((x, y, z)) = world_position(Some(natives)) else {
                return "POSITION NOT FOUND".to_owned();
            };
            let args = [
                u64::from(f32::to_bits(x)) | (u64::from(f32::to_bits(y)) << 32),
                bits(z),
                bits(15.0),
                0,
                1,
            ];
            // SAFETY: the handler was found by hash; the point, a 15 m radius
            // and "any model" are its arguments.
            let Some(ret) = (unsafe { invoke(natives.get_closest_vehicle, &args) }) else {
                return "NEAREST CAR NOT FOUND".to_owned();
            };
            let (v0, v1) = (ret[0], ret[1]);
            if !entity_present((v0, v1)) {
                return "NO CAR NEARBY".to_owned();
            }
            // SAFETY: the handler was found by hash; seat -1 is the driver's.
            let Some(_) = (unsafe {
                invoke(
                    natives.set_ped_into_vehicle,
                    &[p0, p1, v0, v1, u64::from(u32::MAX)],
                )
            }) else {
                return "ENTER CAR NOT FOUND".to_owned();
            };
            "ENTERED CAR".to_owned()
        }
        Action::ExplodeVehicle => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some(vehicle) = vehicle_ref(Some(natives)) else {
                return "NOT IN A VEHICLE".to_owned();
            };
            let Some((x, y, z)) = entity_position(Some(natives), vehicle) else {
                return "POSITION NOT FOUND".to_owned();
            };
            let args = [
                u64::from(f32::to_bits(x)) | (u64::from(f32::to_bits(y)) << 32),
                bits(z),
                1,
                bits(1.0),
                1,
                0,
                bits(0.0),
            ];
            // SAFETY: the handler was found by hash; a type-1 explosion of
            // scale 1 at the car is its arguments.
            let Some(_) = (unsafe { invoke(natives.add_explosion, &args) }) else {
                return "EXPLOSION NOT FOUND".to_owned();
            };
            "CAR EXPLODED".to_owned()
        }
        Action::SetGravity(level) => {
            let level = level.clamp(0, 3);
            let Some(_) =
                (unsafe { invoke(natives.and_then(|n| n.set_gravity_level), &[level as u64]) })
            else {
                return "GRAVITY NOT FOUND".to_owned();
            };
            format!("GRAVITY LEVEL {level}")
        }
        Action::SetTimeScale(scale) => {
            let scale = scale.clamp(0.5, 2.0);
            let Some(_) =
                (unsafe { invoke(natives.and_then(|n| n.set_time_scale), &[bits(scale)]) })
            else {
                return "GAME SPEED NOT FOUND".to_owned();
            };
            format!("GAME SPEED {scale:.2}x")
        }
        Action::SetStuntJumps(on) => {
            let Some(_) = (unsafe {
                invoke(
                    natives.and_then(|n| n.set_stunt_jumps_can_trigger),
                    &[u64::from(on)],
                )
            }) else {
                return "STUNT JUMPS NOT FOUND".to_owned();
            };
            if on {
                "STUNT JUMPS ON".to_owned()
            } else {
                "STUNT JUMPS OFF".to_owned()
            }
        }
        Action::ClearArea => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((x, y, z)) = world_position(Some(natives)) else {
                return "POSITION NOT FOUND".to_owned();
            };
            let args = [
                u64::from(f32::to_bits(x)) | (u64::from(f32::to_bits(y)) << 32),
                bits(z),
                bits(50.0),
                0,
            ];
            // SAFETY: the handler was found by hash; the point, a 50 m radius
            // and the flags are its arguments.
            let Some(_) = (unsafe { invoke(natives.clear_area, &args) }) else {
                return "CLEAR AREA NOT FOUND".to_owned();
            };
            "AREA CLEARED".to_owned()
        }
        Action::ExplosionAhead => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((x, y, z)) = world_position(Some(natives)) else {
                return "POSITION NOT FOUND".to_owned();
            };
            let (fx, fy, _) = forward(places).unwrap_or((1.0, 0.0, 0.0));
            let (tx, ty) = (x + fx * 8.0, y + fy * 8.0);
            let args = [
                u64::from(f32::to_bits(tx)) | (u64::from(f32::to_bits(ty)) << 32),
                bits(z),
                1,
                bits(1.0),
                1,
                0,
                bits(0.0),
            ];
            // SAFETY: the handler was found by hash; a type-1 explosion eight
            // metres ahead is its arguments.
            let Some(_) = (unsafe { invoke(natives.add_explosion, &args) }) else {
                return "EXPLOSION NOT FOUND".to_owned();
            };
            "BOOM".to_owned()
        }
        Action::SetDensity(value) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let value = value.clamp(0.0, 1.0);
            let args = [bits(value)];
            // SAFETY: the handlers were found by hash; one multiplier value.
            let (a, b, c) = unsafe {
                (
                    invoke(natives.set_ped_density, &args),
                    invoke(natives.set_ambient_ped_density, &args),
                    invoke(natives.set_scenario_ped_density, &args),
                )
            };
            if a.is_none() && b.is_none() && c.is_none() {
                return "DENSITY NOT FOUND".to_owned();
            }
            format!("DENSITY {value:.2}")
        }
        Action::SetInfiniteClip(on) => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            // SAFETY: the handler was found by hash; the ped and the flag are
            // its arguments.
            let Some(_) =
                (unsafe { invoke(natives.set_ped_infinite_ammo_clip, &[p0, p1, u64::from(on)]) })
            else {
                return "INFINITE CLIP NOT FOUND".to_owned();
            };
            if on {
                "INFINITE CLIP".to_owned()
            } else {
                "NORMAL CLIP".to_owned()
            }
        }
        Action::PanicReset => {
            // A paused clock is a game byte, not a held flag, so it is put
            // back here; writing 0 when it was never paused changes nothing.
            // SAFETY: `clock_paused` is a pattern-derived global in the image.
            unsafe { std::ptr::write_unaligned(places.clock_paused as *mut u8, 0) };
            clear_holds();
            if let Some(natives) = natives {
                let args = [bits(1.0)];
                // SAFETY: the handlers were found by hash; one value each.
                let _ = unsafe { invoke(natives.set_time_scale, &args) };
                let _ = unsafe { invoke(natives.set_gravity_level, &[0]) };
                let _ = unsafe { invoke(natives.set_ped_density, &args) };
                let _ = unsafe { invoke(natives.set_ambient_ped_density, &args) };
                let _ = unsafe { invoke(natives.set_scenario_ped_density, &args) };
                if let Some((p0, p1)) = ped_ref(Some(natives)) {
                    // SAFETY: the handlers were found by hash; the ped and the
                    // normal value of each switch are their arguments.
                    unsafe {
                        let _ = invoke(natives.set_entity_visible, &[p0, p1, 1]);
                        let _ = invoke(natives.set_entity_collision, &[p0, p1, 1, 0, 0]);
                        let _ = invoke(natives.set_entity_invincible, &[p0, p1, 0]);
                        let _ = invoke(natives.set_entity_can_be_damaged, &[p0, p1, 1]);
                        let _ = invoke(natives.set_ped_infinite_ammo_clip, &[p0, p1, 0]);
                        let _ = invoke(natives.set_ped_can_be_knocked_off_vehicle, &[p0, p1, 1]);
                        let _ = set_entity_velocity(natives, (p0, p1), (0.0, 0.0, 0.0));
                        let _ = invoke(natives.set_police_ignore_player, &[p0, p1, 0]);
                        let _ = invoke(natives.set_everyone_ignore_player, &[p0, p1, 0]);
                        let _ = invoke(natives.set_ped_can_ragdoll, &[p0, p1, 1]);
                    }
                }
                let _ = unsafe { invoke(natives.set_stunt_jumps_can_trigger, &[1]) };
            }
            if let Some(natives) = natives
                && let Some((v0, v1)) = vehicle_ref(Some(natives))
            {
                // SAFETY: the handler was found by hash; the vehicle reference
                // and the switch's normal value are its arguments.
                unsafe {
                    let _ = invoke(natives.set_entity_invincible, &[v0, v1, 0]);
                    let _ = invoke(natives.set_vehicle_tyres_can_burst, &[v0, v1, 1]);
                    let _ = invoke(natives.set_vehicle_can_be_targetted, &[v0, v1, 1]);
                    let _ = invoke(natives.set_vehicle_engine_on, &[v0, v1, 1, 1, 0]);
                    let _ = invoke(natives.set_vehicle_doors_locked, &[v0, v1, 1]);
                    let _ = invoke(natives.set_vehicle_lights, &[v0, v1, 0]);
                    let _ = invoke(natives.set_vehicle_fullbeam, &[v0, v1, 0]);
                    let _ = invoke(natives.set_vehicle_indicator_lights, &[v0, v1, 0, 0]);
                    let _ = invoke(natives.set_vehicle_alarm, &[v0, v1, 0]);
                    let _ = invoke(natives.set_vehicle_undriveable, &[v0, v1, 0]);
                }
            }
            "ALL SWITCHES RESET".to_owned()
        }
        Action::FunState => {
            enable_fun_holds();
            // The held switches are re-applied every tick anyway, so the
            // preset only has to turn them on.
            "FUN PRESET ON".to_owned()
        }
        Action::BringVehicle => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((x, y, z)) = world_position(Some(natives)) else {
                return "POSITION NOT FOUND".to_owned();
            };
            let (fx, fy, _) = forward(places).unwrap_or((1.0, 0.0, 0.0));
            let near = closest_vehicle(natives, x, y, z, 200.0);
            let Some((v0, v1)) = near else {
                return "NO CAR NEARBY".to_owned();
            };
            if !teleport_entity(natives, (v0, v1), x + fx * 6.0, y + fy * 6.0, z) {
                return "CAR TELEPORT NOT FOUND".to_owned();
            }
            // SAFETY: the vehicle reference and the three flags are its args.
            let _ = unsafe { invoke(natives.set_vehicle_on_ground_properly, &[v0, v1, 1, 0, 1]) };
            "CAR BROUGHT TO YOU".to_owned()
        }
        Action::VehicleToWaypoint => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((wx, wy, wz)) = waypoint(natives) else {
                return "NO WAYPOINT SET".to_owned();
            };
            let Some((x, y, z)) = world_position(Some(natives)) else {
                return "POSITION NOT FOUND".to_owned();
            };
            let Some(vehicle) = closest_vehicle(natives, x, y, z, 200.0) else {
                return "NO CAR NEARBY".to_owned();
            };
            if !teleport_entity(natives, vehicle, wx, wy, wz) {
                return "CAR TELEPORT NOT FOUND".to_owned();
            }
            "CAR SENT TO WAYPOINT".to_owned()
        }
        Action::SelectWeapon(index) => {
            let Some((label, name)) = WEAPONS.get(index as usize).copied() else {
                return "BAD WEAPON".to_owned();
            };
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let hash = u64::from(joaat(name.as_bytes()));
            // SAFETY: the handler was found by hash; the ped reference, the
            // weapon id, the equip flag and the left-hand flag are its args.
            let Some(_) =
                (unsafe { invoke(natives.set_current_ped_weapon, &[p0, p1, hash, 1, 0]) })
            else {
                return "WEAPON SELECT NOT FOUND".to_owned();
            };
            format!("WEAPON {label} (if owned)")
        }
        Action::SetFlight(on) => {
            if on && natives.map_or(true, |n| n.set_entity_velocity.is_none()) {
                HELD.lock().unwrap_or_else(|e| e.into_inner()).flight = false;
                return "FLIGHT VELOCITY NOT FOUND".to_owned();
            }
            if !on {
                FLIGHT_INPUT.store(0, Ordering::Relaxed);
                if let (Some(natives), Some(ped)) = (natives, ped_ref(natives)) {
                    let _ = set_entity_velocity(natives, ped, (0.0, 0.0, 0.0));
                }
            }
            if on {
                "FLIGHT ON (WASD, SPACE, CTRL)".to_owned()
            } else {
                "FLIGHT OFF".to_owned()
            }
        }
        Action::FlightMove => {
            if !hold(Hold::Flight) {
                return String::new();
            }
            let Some(natives) = natives else {
                return String::new();
            };
            let Some(ped) = ped_ref(Some(natives)) else {
                return String::new();
            };
            let Some((forward_x, forward_y, _)) = forward(places) else {
                return String::new();
            };
            let input = FLIGHT_INPUT.load(Ordering::Relaxed);
            let speed = crate::config::get().flight_speed as f32;
            let Some(velocity) = flight_velocity((forward_x, forward_y), input, speed) else {
                return String::new();
            };
            let _ = set_entity_velocity(natives, ped, velocity);
            String::new()
        }
        Action::SuperJump => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((p0, p1)) = ped_ref(Some(natives)) else {
                return "NO PLAYER YET".to_owned();
            };
            let (fx, fy, _) = forward(places).unwrap_or((0.0, 1.0, 0.0));
            let vx = fx * 4.0;
            let vy = fy * 4.0;
            if !set_entity_velocity(natives, (p0, p1), (vx, vy, 9.0)) {
                return "VELOCITY NOT FOUND".to_owned();
            }
            "SUPER JUMP".to_owned()
        }
        Action::WaypointTeleport => {
            let Some(natives) = natives else {
                return "NATIVES NOT FOUND".to_owned();
            };
            let Some((x, y, z)) = waypoint(natives) else {
                return "NO WAYPOINT SET".to_owned();
            };
            if !teleport_to(Some(natives), x, y, z) {
                return "TELEPORT NOT FOUND".to_owned();
            }
            "TELEPORTED TO WAYPOINT".to_owned()
        }
        Action::SaveSlot(n) => {
            let Some(index) = (n >= 0)
                .then_some(n as usize)
                .filter(|i| *i < crate::config::SLOTS)
            else {
                return "BAD SLOT".to_owned();
            };
            let Some((x, y, z)) = world_position(natives) else {
                return "POSITION NOT FOUND".to_owned();
            };
            crate::config::update(|config| {
                config.slots[index] = Some(crate::config::Slot { x, y, z });
            });
            format!("SLOT {} SAVED", index + 1)
        }
        Action::LoadSlot(n) => {
            let Some(index) = (n >= 0)
                .then_some(n as usize)
                .filter(|i| *i < crate::config::SLOTS)
            else {
                return "BAD SLOT".to_owned();
            };
            let Some(slot) = crate::config::get().slots[index] else {
                return format!("SLOT {} EMPTY", index + 1);
            };
            if !teleport_to(natives, slot.x, slot.y, slot.z) {
                return "TELEPORT NOT FOUND".to_owned();
            }
            format!("SLOT {} LOADED", index + 1)
        }
        Action::JumpVertical(metres) => {
            let Some((x, y, z)) = world_position(natives) else {
                return "POSITION NOT FOUND".to_owned();
            };
            if !teleport_to(natives, x, y, z + metres) {
                return "TELEPORT NOT FOUND".to_owned();
            }
            format!("MOVED {metres:.0}M UP")
        }
        Action::ClockTime(hour, minute) => {
            let (hour, minute) = (hour.rem_euclid(24), minute.clamp(0, 59));
            let set: ClockSet = unsafe {
                // SAFETY: `ClockSet`, found by pattern; (hour, minute, second).
                std::mem::transmute(places.clock_set)
            };
            // SAFETY: the hour and minute are in range and the call runs on
            // the title's thread.
            unsafe { set(hour, minute, 0) };
            format!("TIME {hour:02}:{minute:02}")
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
    if matches!(action, Action::FlightMove) {
        return;
    }
    crate::hooks::log_line(&format!("action {} -> {message}", action.describe()));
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

/// Refreshes the cached wanted level, clears it again if never-wanted is on,
/// and re-queues every switch the menu holds. Runs in the `After` routine, on
/// the title's thread.
#[cfg(windows)]
fn refresh() {
    apply_holds();
    // The density multipliers only last a frame, so a density below or above
    // normal is applied every frame rather than held like the switches.
    let density = crate::config::get().density;
    if (density - 1.0).abs() > 0.001 {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if !queue.iter().any(|a| matches!(a, Action::SetDensity(_))) {
            queue.push_back(Action::SetDensity(density));
        }
    }
    if HELD.lock().unwrap_or_else(|e| e.into_inner()).flight {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if !queue
            .iter()
            .any(|action| matches!(action, Action::FlightMove))
        {
            queue.push_back(Action::FlightMove);
        }
    }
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

/// Re-applies the switches the menu holds, about every 15 calls (a second or
/// two), because the game's own scripts set the same state back. Runs on the
/// title's thread; the actions still go through the title's queue.
#[cfg(windows)]
fn apply_holds() {
    static CALLS: AtomicU32 = AtomicU32::new(0);
    if CALLS.fetch_add(1, Ordering::Relaxed) % 15 != 0 {
        return;
    }
    let held = *HELD.lock().unwrap_or_else(|e| e.into_inner());
    let wanted: Vec<Action> = [
        held.invincible.then_some(Action::SetInvincible(true)),
        held.police_ignore.then_some(Action::SetPoliceIgnore(true)),
        held.vehicle_invincible
            .then_some(Action::SetVehicleInvincible(true)),
        held.no_tracking
            .then_some(Action::SetVehicleNoTracking(true)),
        held.tyres.then_some(Action::SetVehicleTyres(true)),
        held.invisible.then_some(Action::SetInvisible(true)),
        held.no_ragdoll.then_some(Action::SetNoRagdoll(true)),
        held.ignore_everyone.then_some(Action::SetIgnored(true)),
        held.no_collision.then_some(Action::SetNoCollision(true)),
        held.flight.then_some(Action::SetFlight(true)),
        held.stamina.then_some(Action::RestoreStamina),
        held.seatbelt.then_some(Action::SetSeatbelt(true)),
        held.infinite_clip.then_some(Action::SetInfiniteClip(true)),
        held.engine_on.then_some(Action::SetEngine(true)),
        held.doors_locked.then_some(Action::SetDoorsLocked(true)),
        held.lights_on.then_some(Action::SetLights(true)),
        held.full_beam.then_some(Action::SetFullBeam(true)),
        held.hazards.then_some(Action::SetHazards(true)),
        held.alarm.then_some(Action::SetAlarm(true)),
        held.undriveable.then_some(Action::SetUndriveable(true)),
        held.stunt_jumps.then_some(Action::SetStuntJumps(true)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    for action in wanted {
        let same = queue
            .iter()
            .any(|queued| std::mem::discriminant(queued) == std::mem::discriminant(&action));
        if !same {
            queue.push_back(action);
        }
    }
}

// The returns the hook has taken, per thread: the title's update thread
// pushes one per call of `CheatsUpdate` and pops one per return.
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
    refresh();
    drain_queue();
}

/// The start summary: the places found and the natives, for the log.
#[cfg(windows)]
fn summarise(natives: &Natives) -> String {
    let fields = [
        (natives.player_ped_id.is_some(), "ped"),
        (natives.get_entity_coords.is_some(), "position"),
        (natives.set_entity_coords.is_some(), "teleport"),
        (natives.clear_player_wanted_level.is_some(), "clear"),
        (natives.set_entity_invincible.is_some(), "invincible"),
        (natives.set_entity_can_be_damaged.is_some(), "damage"),
        (natives.get_entity_max_health.is_some(), "max health"),
        (natives.set_entity_health.is_some(), "health"),
        (natives.set_police_ignore_player.is_some(), "police"),
        (natives.get_vehicle_ped_is_using.is_some(), "vehicle"),
        (natives.set_vehicle_strong.is_some(), "strong car"),
        (natives.set_vehicle_tyres_can_burst.is_some(), "tyres"),
        (natives.set_vehicle_can_be_targetted.is_some(), "tracking"),
        (natives.set_vehicle_body_health.is_some(), "body"),
        (natives.set_vehicle_engine_health.is_some(), "engine"),
        (natives.set_ped_money.is_some(), "set money"),
        (natives.get_ped_money.is_some(), "get money"),
        (natives.set_entity_visible.is_some(), "visible"),
        (natives.set_ped_can_ragdoll.is_some(), "ragdoll"),
        (natives.set_ped_move_rate_override.is_some(), "run speed"),
        (natives.set_everyone_ignore_player.is_some(), "ignore"),
        (natives.set_max_wanted_level.is_some(), "max wanted"),
        (natives.set_ped_accuracy.is_some(), "accuracy"),
        (natives.clear_ped_blood_damage.is_some(), "clean ped"),
        (natives.restore_ped_stamina.is_some(), "stamina"),
        (natives.get_ped_max_stamina.is_some(), "max stamina"),
        (natives.set_entity_collision.is_some(), "collision"),
        (natives.set_vehicle_on_ground_properly.is_some(), "upright"),
        (natives.set_vehicle_forward_speed.is_some(), "forward speed"),
        (natives.modify_vehicle_top_speed.is_some(), "top speed"),
        (natives.set_vehicle_engine_on.is_some(), "engine"),
        (natives.set_vehicle_doors_locked.is_some(), "doors"),
        (natives.set_vehicle_lights.is_some(), "lights"),
        (natives.set_vehicle_fullbeam.is_some(), "full beam"),
        (natives.set_vehicle_indicator_lights.is_some(), "hazards"),
        (natives.set_vehicle_dirt_level.is_some(), "dirt"),
        (natives.set_vehicle_alarm.is_some(), "alarm"),
        (natives.set_vehicle_undriveable.is_some(), "undriveable"),
        (
            natives.set_ped_can_be_knocked_off_vehicle.is_some(),
            "seatbelt",
        ),
        (natives.set_ped_into_vehicle.is_some(), "enter car"),
        (natives.get_closest_vehicle.is_some(), "closest car"),
        (natives.set_gravity_level.is_some(), "gravity"),
        (natives.set_time_scale.is_some(), "game speed"),
        (natives.set_stunt_jumps_can_trigger.is_some(), "stunt jumps"),
        (natives.clear_area.is_some(), "clear area"),
        (natives.add_explosion.is_some(), "explosion"),
        (natives.set_ped_density.is_some(), "density"),
        (natives.set_ambient_ped_density.is_some(), "ambient density"),
        (
            natives.set_scenario_ped_density.is_some(),
            "scenario density",
        ),
        (natives.get_waypoint_coords.is_some(), "waypoint"),
        (
            natives.set_ped_infinite_ammo_clip.is_some(),
            "infinite clip",
        ),
        (natives.stat_id_get_int.is_some(), "stat get"),
        (natives.stat_id_is_valid.is_some(), "stat valid"),
        (natives.get_inventory_id.is_some(), "inventory"),
        (natives.inventory_item_count.is_some(), "item count"),
        (natives.inventory_get_item.is_some(), "item read"),
        (natives.inventory_item_data.is_some(), "item data"),
        (natives.inventory_item_child.is_some(), "item child"),
        (natives.set_entity_velocity.is_some(), "velocity"),
        (natives.set_current_ped_weapon.is_some(), "weapon select"),
    ];
    let total = fields.len();
    let missing: Vec<&str> = fields
        .iter()
        .filter(|(found, _)| !found)
        .map(|(_, name)| *name)
        .collect();
    if missing.is_empty() {
        format!(
            "mod menu v{VERSION}: {} places, natives {}/{total}",
            PATTERNS.len(),
            natives.found()
        )
    } else {
        format!(
            "mod menu v{VERSION}: {} places, natives {}/{total} (no {})",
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
    FOUND_NATIVES.store(natives.found(), Ordering::Relaxed);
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
            Action::SetInvincible(on) => {
                if *on {
                    "QUEUED HEALTH ON".to_owned()
                } else {
                    "QUEUED HEALTH OFF".to_owned()
                }
            }
            Action::SetPoliceIgnore(on) => {
                if *on {
                    "QUEUED POLICE IGNORE".to_owned()
                } else {
                    "QUEUED POLICE WATCH".to_owned()
                }
            }
            Action::SetVehicleInvincible(on) => {
                if *on {
                    "QUEUED CAR INVINCIBLE".to_owned()
                } else {
                    "QUEUED CAR DAMAGE".to_owned()
                }
            }
            Action::SetVehicleNoTracking(on) => {
                if *on {
                    "QUEUED NO TRACKING".to_owned()
                } else {
                    "QUEUED TRACKABLE".to_owned()
                }
            }
            Action::SetVehicleTyres(on) => {
                if *on {
                    "QUEUED STRONG TYRES".to_owned()
                } else {
                    "QUEUED NORMAL TYRES".to_owned()
                }
            }
            Action::RefillHealth => "QUEUED REFILL".to_owned(),
            Action::RepairVehicle => "QUEUED REPAIR".to_owned(),
            Action::ProbeCash => "QUEUED CASH PROBE".to_owned(),
            Action::IncreaseMoney(amount) => format!("QUEUED CASH +${amount}"),
            Action::PanicReset => "QUEUED PANIC RESET".to_owned(),
            Action::FunState => "QUEUED FUN PRESET".to_owned(),
            Action::BringVehicle => "QUEUED BRING CAR".to_owned(),
            Action::VehicleToWaypoint => "QUEUED CAR TO WAYPOINT".to_owned(),
            Action::SelectWeapon(index) => {
                let name = WEAPONS
                    .get(*index as usize)
                    .map_or("?", |(label, _)| *label);
                format!("QUEUED WEAPON {name}")
            }
            Action::SuperJump => "QUEUED SUPER JUMP".to_owned(),
            Action::SetFlight(on) => queued(*on, "FLIGHT ON", "FLIGHT OFF"),
            Action::FlightMove => "QUEUED FLIGHT UPDATE".to_owned(),
            Action::ClockTime(hour, minute) => format!("QUEUED TIME {hour:02}:{minute:02}"),
            Action::SetInvisible(on) => queued(*on, "INVISIBLE", "VISIBLE"),
            Action::SetNoRagdoll(on) => queued(*on, "NO RAGDOLL", "RAGDOLL"),
            Action::SetIgnored(on) => queued(*on, "IGNORE ON", "IGNORE OFF"),
            Action::SetNoCollision(on) => queued(*on, "NO COLLISION", "COLLISION"),
            Action::SetMoveRate(rate) => format!("QUEUED RUN SPEED {rate:.1}x"),
            Action::SetAccuracy(value) => format!("QUEUED ACCURACY {value}"),
            Action::CleanPlayer => "QUEUED CLEAN UP".to_owned(),
            Action::SetMaxWanted(level) => format!("QUEUED MAX WANTED {level}"),
            Action::RestoreStamina => "QUEUED STAMINA".to_owned(),
            Action::FlipVehicle => "QUEUED UPRIGHT CAR".to_owned(),
            Action::BoostVehicle => "QUEUED SPEED BOOST".to_owned(),
            Action::StopVehicle => "QUEUED STOP CAR".to_owned(),
            Action::SetEngine(on) => queued(*on, "ENGINE ON", "ENGINE OFF"),
            Action::SetDoorsLocked(on) => queued(*on, "LOCK DOORS", "UNLOCK DOORS"),
            Action::SetLights(on) => queued(*on, "LIGHTS ON", "LIGHTS OFF"),
            Action::SetFullBeam(on) => queued(*on, "FULL BEAM", "BEAM NORMAL"),
            Action::SetHazards(on) => queued(*on, "HAZARDS ON", "HAZARDS OFF"),
            Action::CleanVehicle => "QUEUED CLEAN CAR".to_owned(),
            Action::SetAlarm(on) => queued(*on, "ALARM ON", "ALARM OFF"),
            Action::SetUndriveable(on) => queued(*on, "CAR DISABLED", "CAR DRIVEABLE"),
            Action::SetSeatbelt(on) => queued(*on, "SEATBELT ON", "SEATBELT OFF"),
            Action::EnterNearestVehicle => "QUEUED ENTER CAR".to_owned(),
            Action::ExplodeVehicle => "QUEUED EXPLODE CAR".to_owned(),
            Action::SetGravity(level) => format!("QUEUED GRAVITY {level}"),
            Action::SetTimeScale(scale) => format!("QUEUED GAME SPEED {scale:.2}x"),
            Action::SetStuntJumps(on) => queued(*on, "STUNT JUMPS ON", "STUNT JUMPS OFF"),
            Action::ClearArea => "QUEUED CLEAR AREA".to_owned(),
            Action::ExplosionAhead => "QUEUED EXPLOSION".to_owned(),
            Action::SetDensity(value) => format!("QUEUED DENSITY {value:.2}"),
            Action::SetInfiniteClip(on) => queued(*on, "INFINITE CLIP", "NORMAL CLIP"),
            Action::WaypointTeleport => "QUEUED WAYPOINT".to_owned(),
            Action::SaveSlot(n) => format!("QUEUED SAVE SLOT {n}"),
            Action::LoadSlot(n) => format!("QUEUED LOAD SLOT {n}"),
            Action::JumpVertical(metres) => format!("QUEUED UP {metres:.0}M"),
            Action::CheatProbe(n) => format!("QUEUED CHEAT PROBE {n}"),
        }
    }
}

/// The queued words for a switch.
fn queued(on: bool, yes: &str, no: &str) -> String {
    format!("QUEUED {}", if on { yes } else { no })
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

/// Whether a held switch is on.
#[cfg(windows)]
pub fn hold(hold: Hold) -> bool {
    if hold == Hold::NeverWanted {
        return never_wanted();
    }
    if hold == Hold::ClockPaused {
        return clock_paused();
    }
    let held = *HELD.lock().unwrap_or_else(|e| e.into_inner());
    match hold {
        Hold::Invincible => held.invincible,
        Hold::PoliceIgnore => held.police_ignore,
        Hold::VehicleInvincible => held.vehicle_invincible,
        Hold::NoTracking => held.no_tracking,
        Hold::Tyres => held.tyres,
        Hold::Invisible => held.invisible,
        Hold::NoRagdoll => held.no_ragdoll,
        Hold::IgnoreEveryone => held.ignore_everyone,
        Hold::NoCollision => held.no_collision,
        Hold::Flight => held.flight,
        Hold::Stamina => held.stamina,
        Hold::Seatbelt => held.seatbelt,
        Hold::InfiniteClip => held.infinite_clip,
        Hold::EngineOn => held.engine_on,
        Hold::DoorsLocked => held.doors_locked,
        Hold::LightsOn => held.lights_on,
        Hold::FullBeam => held.full_beam,
        Hold::Hazards => held.hazards,
        Hold::Alarm => held.alarm,
        Hold::Undriveable => held.undriveable,
        Hold::StuntJumps => held.stunt_jumps,
        Hold::NeverWanted | Hold::ClockPaused => false,
    }
}

/// Sets a held switch on or off, queues it now, and says so. While it is on,
/// the `After` routine re-queues it so the game cannot set it back.
#[cfg(windows)]
pub fn set_hold(hold: Hold, on: bool) -> String {
    if hold == Hold::NeverWanted {
        return set_never_wanted(on);
    }
    if hold == Hold::ClockPaused {
        return ask(Action::ClockPause(on));
    }
    {
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        match hold {
            Hold::Invincible => held.invincible = on,
            Hold::PoliceIgnore => held.police_ignore = on,
            Hold::VehicleInvincible => held.vehicle_invincible = on,
            Hold::NoTracking => held.no_tracking = on,
            Hold::Tyres => held.tyres = on,
            Hold::Invisible => held.invisible = on,
            Hold::NoRagdoll => held.no_ragdoll = on,
            Hold::IgnoreEveryone => held.ignore_everyone = on,
            Hold::NoCollision => held.no_collision = on,
            Hold::Flight => {
                held.flight = on;
                if !on {
                    FLIGHT_INPUT.store(0, Ordering::Relaxed);
                }
            }
            Hold::Stamina => held.stamina = on,
            Hold::Seatbelt => held.seatbelt = on,
            Hold::InfiniteClip => held.infinite_clip = on,
            Hold::EngineOn => held.engine_on = on,
            Hold::DoorsLocked => held.doors_locked = on,
            Hold::LightsOn => held.lights_on = on,
            Hold::FullBeam => held.full_beam = on,
            Hold::Hazards => held.hazards = on,
            Hold::Alarm => held.alarm = on,
            Hold::Undriveable => held.undriveable = on,
            Hold::StuntJumps => held.stunt_jumps = on,
            Hold::NeverWanted | Hold::ClockPaused => {}
        }
    }
    let _ = ask(hold_action(hold, on));
    match (hold, on) {
        (Hold::Invincible, true) => "HEALTH: NEVER DIES".to_owned(),
        (Hold::Invincible, false) => "HEALTH: NORMAL".to_owned(),
        (Hold::PoliceIgnore, true) => "POLICE IGNORE YOU".to_owned(),
        (Hold::PoliceIgnore, false) => "POLICE WATCH YOU".to_owned(),
        (Hold::VehicleInvincible, true) => "CAR: INDESTRUCTIBLE".to_owned(),
        (Hold::VehicleInvincible, false) => "CAR: DAMAGE ON".to_owned(),
        (Hold::NoTracking, true) => "CAR: NO TRACKING".to_owned(),
        (Hold::NoTracking, false) => "CAR: TRACKABLE".to_owned(),
        (Hold::Tyres, true) => "TYRES: NEVER BURST".to_owned(),
        (Hold::Tyres, false) => "TYRES: NORMAL".to_owned(),
        (Hold::Invisible, true) => "INVISIBLE".to_owned(),
        (Hold::Invisible, false) => "VISIBLE".to_owned(),
        (Hold::NoRagdoll, true) => "NO RAGDOLL".to_owned(),
        (Hold::NoRagdoll, false) => "RAGDOLL ON".to_owned(),
        (Hold::IgnoreEveryone, true) => "EVERYONE IGNORES YOU".to_owned(),
        (Hold::IgnoreEveryone, false) => "EVERYONE SEES YOU".to_owned(),
        (Hold::NoCollision, true) => "NO COLLISION".to_owned(),
        (Hold::NoCollision, false) => "COLLISION ON".to_owned(),
        (Hold::Flight, true) => "FLIGHT ON (WASD, SPACE, CTRL)".to_owned(),
        (Hold::Flight, false) => "FLIGHT OFF".to_owned(),
        (Hold::Stamina, true) => "STAMINA: ENDLESS".to_owned(),
        (Hold::Stamina, false) => "STAMINA: NORMAL".to_owned(),
        (Hold::Seatbelt, true) => "SEATBELT ON".to_owned(),
        (Hold::Seatbelt, false) => "SEATBELT OFF".to_owned(),
        (Hold::InfiniteClip, true) => "INFINITE CLIP".to_owned(),
        (Hold::InfiniteClip, false) => "NORMAL CLIP".to_owned(),
        (Hold::EngineOn, true) => "ENGINE: ALWAYS ON".to_owned(),
        (Hold::EngineOn, false) => "ENGINE: NORMAL".to_owned(),
        (Hold::DoorsLocked, true) => "DOORS: LOCKED".to_owned(),
        (Hold::DoorsLocked, false) => "DOORS: UNLOCKED".to_owned(),
        (Hold::LightsOn, true) => "LIGHTS: ALWAYS ON".to_owned(),
        (Hold::LightsOn, false) => "LIGHTS: NORMAL".to_owned(),
        (Hold::FullBeam, true) => "FULL BEAM".to_owned(),
        (Hold::FullBeam, false) => "BEAM NORMAL".to_owned(),
        (Hold::Hazards, true) => "HAZARDS ON".to_owned(),
        (Hold::Hazards, false) => "HAZARDS OFF".to_owned(),
        (Hold::Alarm, true) => "ALARM ON".to_owned(),
        (Hold::Alarm, false) => "ALARM OFF".to_owned(),
        (Hold::Undriveable, true) => "CAR DISABLED".to_owned(),
        (Hold::Undriveable, false) => "CAR DRIVEABLE".to_owned(),
        (Hold::StuntJumps, true) => "STUNT JUMPS ON".to_owned(),
        (Hold::StuntJumps, false) => "STUNT JUMPS OFF".to_owned(),
        (Hold::NeverWanted, _) => "NEVER WANTED".to_owned(),
        (Hold::ClockPaused, true) => "TIME FROZEN".to_owned(),
        (Hold::ClockPaused, false) => "TIME RUNNING".to_owned(),
    }
}

/// The action that applies a held switch.
#[cfg(windows)]
fn hold_action(hold: Hold, on: bool) -> Action {
    match hold {
        Hold::Invincible | Hold::NeverWanted => Action::SetInvincible(on),
        Hold::PoliceIgnore => Action::SetPoliceIgnore(on),
        Hold::VehicleInvincible => Action::SetVehicleInvincible(on),
        Hold::NoTracking => Action::SetVehicleNoTracking(on),
        Hold::Tyres => Action::SetVehicleTyres(on),
        Hold::Invisible => Action::SetInvisible(on),
        Hold::NoRagdoll => Action::SetNoRagdoll(on),
        Hold::IgnoreEveryone => Action::SetIgnored(on),
        Hold::NoCollision => Action::SetNoCollision(on),
        Hold::Flight => Action::SetFlight(on),
        Hold::Stamina => Action::RestoreStamina,
        Hold::Seatbelt => Action::SetSeatbelt(on),
        Hold::InfiniteClip => Action::SetInfiniteClip(on),
        Hold::EngineOn => Action::SetEngine(on),
        Hold::DoorsLocked => Action::SetDoorsLocked(on),
        Hold::LightsOn => Action::SetLights(on),
        Hold::FullBeam => Action::SetFullBeam(on),
        Hold::Hazards => Action::SetHazards(on),
        Hold::Alarm => Action::SetAlarm(on),
        Hold::Undriveable => Action::SetUndriveable(on),
        Hold::StuntJumps => Action::SetStuntJumps(on),
        Hold::ClockPaused => Action::ClockPause(on),
    }
}

/// Sets the directional input sampled by the overlay's key watcher.
#[cfg(windows)]
pub fn set_flight_input(input: u32) {
    FLIGHT_INPUT.store(input, Ordering::Relaxed);
}

/// The cash last set or read, or `None` until an amount has been applied.
#[cfg(windows)]
pub fn cash() -> Option<u32> {
    let cash = LAST_CASH.load(Ordering::Relaxed);
    if cash == u32::MAX { None } else { Some(cash) }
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

    #[cfg(windows)]
    #[test]
    fn inventory_id_result_distinguishes_empty_and_invalid_results() {
        assert_eq!(inventory_id_result(42), InventoryIdResult::Ready(42));
        assert_eq!(inventory_id_result(0), InventoryIdResult::NotReady);
        assert_eq!(
            inventory_id_result(0xffff_ffff_c000_0003),
            InventoryIdResult::Invalid(-1_073_741_821)
        );
    }

    #[test]
    fn cash_increase_requires_a_bounded_step_and_exact_stat_change() {
        assert_eq!(checked_cash_target(20_000, 1_000), Some(21_000));
        assert_eq!(checked_cash_target(-1, 1_000), None);
        assert_eq!(checked_cash_target(20_000, 1_500), None);
        assert_eq!(checked_cash_target(i32::MAX, 1_000), None);

        let before = [(0, 20_000), (0x1234, 50_000)];
        assert_eq!(
            exact_cash_stat_increase(&before, &[(0, 21_000), (0x1234, 50_000)], 1_000),
            Some((0, 21_000))
        );
        assert_eq!(
            exact_cash_stat_increase(&before, &[(0, 20_000), (0x1234, 51_000)], 1_000),
            Some((0x1234, 51_000))
        );
        assert_eq!(
            exact_cash_stat_increase(&before, &[(0, 21_000), (0x1234, 51_000)], 1_000),
            None
        );
        assert_eq!(
            exact_cash_stat_increase(&before, &[(0, 20_500), (0x1234, 50_000)], 1_000),
            None
        );
    }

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
            Action::SetInvincible(true),
            Action::SetPoliceIgnore(false),
            Action::SetVehicleInvincible(true),
            Action::SetVehicleNoTracking(true),
            Action::SetVehicleTyres(true),
            Action::RefillHealth,
            Action::RepairVehicle,
            Action::ProbeCash,
            Action::IncreaseMoney(5_000),
            Action::SetFlight(true),
            Action::SetFlight(false),
            Action::FlightMove,
            Action::ClockTime(12, 0),
            Action::SetInvisible(true),
            Action::SetNoRagdoll(true),
            Action::SetIgnored(false),
            Action::SetNoCollision(true),
            Action::SetMoveRate(1.5),
            Action::SetAccuracy(80),
            Action::CleanPlayer,
            Action::SetMaxWanted(3),
            Action::RestoreStamina,
            Action::FlipVehicle,
            Action::BoostVehicle,
            Action::StopVehicle,
            Action::SetEngine(true),
            Action::SetDoorsLocked(true),
            Action::SetLights(false),
            Action::SetFullBeam(true),
            Action::SetHazards(false),
            Action::CleanVehicle,
            Action::SetAlarm(true),
            Action::SetUndriveable(false),
            Action::SetSeatbelt(true),
            Action::EnterNearestVehicle,
            Action::ExplodeVehicle,
            Action::SetGravity(3),
            Action::SetTimeScale(0.7),
            Action::SetStuntJumps(true),
            Action::ClearArea,
            Action::ExplosionAhead,
            Action::SetDensity(0.4),
            Action::SetInfiniteClip(true),
            Action::WaypointTeleport,
            Action::SaveSlot(2),
            Action::LoadSlot(4),
            Action::JumpVertical(-25.0),
            Action::CheatProbe(3),
            Action::CheatProbe(16),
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
        assert!(Action::IncreaseMoney(5_000).describe().contains("+$5000"));
        assert!(Action::SetFlight(true).describe().contains("FLIGHT ON"));
    }

    #[test]
    fn flight_velocity_uses_normalized_direction_and_vertical_controls() {
        assert_eq!(
            flight_velocity((0.0, 1.0), FLIGHT_FORWARD | FLIGHT_UP, 8.0),
            Some((0.0, 8.0, 8.0))
        );
        assert_eq!(
            flight_velocity((0.0, 1.0), FLIGHT_FORWARD | FLIGHT_RIGHT, 8.0),
            Some((5.656854, 5.656854, 0.0))
        );
        assert_eq!(
            flight_velocity((0.0, 1.0), FLIGHT_DOWN, 8.0),
            Some((0.0, 0.0, -8.0))
        );
        assert_eq!(flight_velocity((0.0, 0.0), FLIGHT_FORWARD, 8.0), None);
        assert_eq!(flight_velocity((0.0, 1.0), FLIGHT_FORWARD, f32::NAN), None);
    }
}
