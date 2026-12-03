# Standalone mod menu for VIctory-NVIDIA (Windows, Rust)

A single-player trainer menu for GTA VI (Xbox Series build `game_scarlett_master.exe`
v1.0.2.1) running through VIctory-NVIDIA. F4 opens it. It is a DLL in
`victory\mods`; it is off only when `VICTORY_MOD_MENU=0`.

The look follows tshadofr/Leila patch 0018: a 400 px panel at 1080 lines
(scaled with the picture), a rose-to-violet header with the name and the page,
a dark gradient body, the picked row on a rose glow with a rounded bar, ON/OFF
as rounded pills, sliders with `‹ value ›`, pages with a chevron, and a footer
with a rose-to-violet rule, a status dot and what the last action said for four
seconds. Text is Windows' own Segoe UI, anti-aliased, drawn into a DIB section
and blended onto a float canvas in the menu's colours.

## Pages and options

**Home** — Player, Abilities, Vehicle, Weapons, Spawn vehicle, World,
Teleport, Money, Info, Settings.

**Player**
- Invincible (`SET_ENTITY_INVINCIBLE` + `SET_ENTITY_CAN_BE_DAMAGED`, held)
- Refill health (to `GET_ENTITY_MAX_HEALTH` with `SET_ENTITY_HEALTH`)
- Heal and armour (the game's cheat 2)
- Wanted level slider 0–6 (Left/Right, `WantedSet` + clear native)
- Clear wanted level
- Never wanted (a poll that clears the level whenever it rises)
- Police ignore you (`SET_POLICE_IGNORE_PLAYER`, held)
- Max wanted level slider 0–5 (`SET_MAX_WANTED_LEVEL`)
- Clean up (`CLEAR_PED_BLOOD_DAMAGE`)

**Abilities**
- Invisible (`SET_ENTITY_VISIBLE` false, held)
- No ragdoll (`SET_PED_CAN_RAGDOLL` false, held)
- Everyone ignores you (`SET_EVERYONE_IGNORE_PLAYER`, held)
- No collision (`SET_ENTITY_COLLISION` false, held)
- Infinite stamina (`_RESTORE_PED_STAMINA` to `_GET_PED_MAX_STAMINA`, held)
- Run speed slider 1.0–2.0× (`SET_PED_MOVE_RATE_OVERRIDE`)
- Accuracy slider 0–100 (`SET_PED_ACCURACY`)
- Super jump (a `SET_ENTITY_VELOCITY` impulse, 4 m/s along the facing
  direction and 9 m/s up; there is no jump-height native in this build)
- Flight (held velocity control using `SET_ENTITY_VELOCITY`; WASD moves along
  the facing direction, Space rises and Ctrl descends; speed slider 2–20).

**Vehicle** (the car the player is in)
- Vehicle invincible (`SET_ENTITY_INVINCIBLE` + `SET_VEHICLE_STRONG`, held)
- No tracking on cars (`SET_VEHICLE_CAN_BE_TARGETTED` false, held)
- Tyres never burst (`SET_VEHICLE_TYRES_CAN_BURST` false, held)
- Seatbelt (`SET_PED_CAN_BE_KNOCKED_OFF_VEHICLE`, held)
- Repair vehicle (body and engine health to 1000)
- Enter nearest car (`GET_CLOSEST_VEHICLE` + `SET_PED_INTO_VEHICLE`)
- Explode car (`ADD_EXPLOSION` at the car)
- Lights & alarm page: Lights, Full beam, Hazards, Alarm, Undriveable
  (`SET_VEHICLE_LIGHTS`, `SET_VEHICLE_FULLBEAM`,
  `SET_VEHICLE_INDICATOR_LIGHTS`, `SET_VEHICLE_ALARM`,
  `SET_VEHICLE_UNDRIVEABLE`)
- Car actions page: Flip upright (`SET_VEHICLE_ON_GROUND_PROPERLY`), Speed
  boost (`SET_VEHICLE_FORWARD_SPEED` + `MODIFY_VEHICLE_TOP_SPEED`), Instant
  stop, Engine on (`SET_VEHICLE_ENGINE_ON`), Doors locked
  (`SET_VEHICLE_DOORS_LOCKED`), Clean car (`SET_VEHICLE_DIRT_LEVEL`),
  Bring nearest car (within 200 m) and Car to waypoint (`SET_ENTITY_COORDS`
  on the vehicle, then on-ground-properly)

**Weapons**
- Infinite clip (`SET_PED_INFINITE_AMMO_CLIP`, held)
- Pistol / SMG / Carbine / Shotgun / Sniper (`SET_CURRENT_PED_WEAPON` with
  the joaat of `WEAPON_PISTOL`, `WEAPON_SMG`, `WEAPON_CARBINERIFLE`,
  `WEAPON_PUMPSHOTGUN`, `WEAPON_SNIPERRIFLE`): switches only if the ped owns
  that weapon, and the footer says so

**Spawn vehicle** — the game's nine vehicle cheats (7–15) plus a readout of
whether the experimental spawner flag is on. See "Spawner" below.

**Money**
- **Increase spendable cash**: choose an increase from $1,000 to $100,000 in
  $1,000 steps. The action calls the game's ped-money setter, verifies its
  getter, then requires exactly one combined-balance stat to increase by the
  requested amount. If either readback fails, it restores the prior ped amount
  and reports whether the rollback verified.
- Spendable total readout uses the combined-balance stat when available.
- **Probe cash rows** (read-only): logs the player's inventory id, the
  `currency_cash` row counts, the item record for rows 0–15 (raw bytes, via
  `_INVENTORY_GET_FULL_INVENTORY_ITEM_DATA`), the two out buffers of
  `INVENTORY_GET_INVENTORY_ITEM`, the child rows of
  `_INVENTORY_GET_INVENTORY_ITEM_CHILD`, and every money stat
  (`moneyownednowpocket` / `bank` / `combined` × the four owner
  permutations) read with `STAT_ID_IS_VALID` + `STAT_ID_GET_INT`. An invalid
  inventory id is reported separately from an inventory that is simply not
  ready. Nothing is written.

**World**
- Hour slider, Sunrise / Noon / Sunset / Midnight (`ClockSet`)
- Freeze time (the clock's pause byte)
- Weather slider and Freeze / Normal weather (the title's weather table)
- Environment page: Gravity slider 0–3 (`SET_GRAVITY_LEVEL`), Game speed
  slider 0.5–2.0× (`SET_TIME_SCALE`), Ped density slider 0–1
  (`SET_PED_DENSITY_MULTIPLIER_THIS_FRAME` and the ambient/scenario
  variants, applied every frame), Stunt jumps (`SET_STUNT_JUMPS_CAN_TRIGGER`,
  held), Clear area 50 m (`CLEAR_AREA`), Explosion ahead (`ADD_EXPLOSION`)

**Teleport**
- Save position, back to the saved position, 10 m and 50 m ahead, 25 m up
  and down (25 m down is the same jump with a negative step)
- To waypoint (`_GET_WAYPOINT_COORDS`, says "NO WAYPOINT SET" when there is
  none)
- Saved slots page: load slot 1–5, and a page to save slot 1–5

**Settings**
- Spawn distance 5 / 25 / 50 m, Spawn inside, Spawn invincible, the spawner
  state, the config file path, reset settings, Cheat test, Tools

**Tools** — Diagnostics, Favourites & keys, Clean state (panic reset), Fun
preset.

**Diagnostics**
- Build (version and natives answered), Installed, Last action, Config path,
  Log path, last log line. Read-only.

**Favourites** — the quick keys as rows (Refill health, Flip car, To waypoint,
Repair car, Panic reset).

**Panic reset** turns every held switch off, unpauses the clock, and restores
time scale 1.0, gravity 0, density 1.0, visibility, collision, ragdoll, ignore,
stunt jumps and the car's switches. **Fun preset** turns on invincible,
infinite clip, seatbelt, stamina, no ragdoll and stunt jumps; the holds apply
on the next tick, like every other held switch.
- Cheat test pages: run the title's own cheat ids 1–16 one at a time and log
  the player's vehicle reference and position before and after each, so the
  ids that actually spawn are known instead of assumed. Every action also
  logs `action <what> -> <result>`; the cash probe logs `inventory probe:`
  and `stat probe` lines to `%LOCALAPPDATA%\victory\logs\mod-menu.log`.
- Kept in `%LOCALAPPDATA%\victory\mod-menu.ini` as `key=value` lines (slots as
  `x,y,z`); a hand-edited or broken file falls back line by line, never stops
  the menu

**Info**
- Position (title-relative, labelled so), time, weather, wanted level, frame
  rate, saved position, install status

Every switch that the game's own scripts can set back is re-applied about
every 15 update calls while it is on. All actions still run through the
title's own deferred queue on the title's own thread; the menu thread only
queues.

## Controls

F4 opens and closes · Up/Down pick · Enter runs · Left/Right change a slider ·
Backspace back a page · Esc closes · 1–9 jump to the main pages. While it is
open the game sees no keyboard.

Quick keys also work with the menu closed: F5 refill health, F6 flip car,
F7 teleport to waypoint, F8 repair car, F9 panic reset. Rows that explode or
clear an area ask a second Enter (within three seconds) before they run. The
menu reopens on the page it was left on (`last_page` in the config), and the
footer shows the build, e.g. `v0.1.0 ready`; the log's start line carries the
same version and the native count.

## How it works

The game's own action functions are found by short byte patterns that must each
occur exactly once in the executable's code — never by address. A pattern that
matches zero times, or more than once, leaves that site empty and the menu item
that needs it says so, instead of guessing. The patterns are for
`game_scarlett_master.exe` 1.0.2.1 only.

The hook is the one call of the title's cheat-input function (`CheatsUpdate`, a
step of its update): the call is redirected to a thunk that runs our code first,
then the original, and on its return hands the title's own deferred queue
(queue 4, the one its cheats go through) the work the menu asked for. Every
action is therefore done by the title's own functions on the title's own
thread.

Script natives (teleport, world position, invincibility, money, vehicle
switches) are found the way ProjectLeonida/mandy finds them: each native
handler starts with `cmp dword [rcx+10h], 0` and stores its own 64-bit hash in
its error block, so the scan reads the hash from every handler and takes the
function start from the `.pdata` unwind table. A hash found at two handlers
names neither and is left off; the start summary says which are missing.

Natives used, with the hashes from modpapi/scripthook-vi's NativeDB for build
`1794606036` (1.0.2.1):

| Native | Hash |
|---|---|
| `PLAYER_PED_ID` | `0x6471F11FF69D8A77` |
| `GET_ENTITY_COORDS` | `0x6C660BB25792A0F9` |
| `SET_ENTITY_COORDS` | `0xF9F5FD94F97BC258` |
| `CLEAR_PLAYER_WANTED_LEVEL` | `0x6D738559B1B46693` |
| `SET_ENTITY_INVINCIBLE` | `0x3BD903475A3C78C9` |
| `SET_ENTITY_CAN_BE_DAMAGED` | `0x46F179E0F2F92ADD` |
| `GET_ENTITY_MAX_HEALTH` | `0x92E8F3C3EA28A89F` |
| `SET_ENTITY_HEALTH` | `0x742054EA53D89812` |
| `SET_POLICE_IGNORE_PLAYER` | `0x3CDC5451252F7504` |
| `GET_VEHICLE_PED_IS_USING` | `0xE5D157829F6B52FE` |
| `SET_VEHICLE_STRONG` | `0x36077FC254CEAAEA` |
| `SET_VEHICLE_TYRES_CAN_BURST` | `0xCAEF901A142F5B16` |
| `SET_VEHICLE_CAN_BE_TARGETTED` | `0x4BB523E9FADAB45F` |
| `SET_VEHICLE_BODY_HEALTH` | `0x0D73985FAA33551B` |
| `SET_VEHICLE_ENGINE_HEALTH` | `0x74B9AB107423A466` |
| `SET_PED_MONEY` | `0x797B3E4A563769F1` |
| `GET_PED_MONEY` | `0x45784518C096EBA4` |
| `SET_ENTITY_VISIBLE` | `0x37B27ED0E86B4B03` |
| `SET_PED_CAN_RAGDOLL` | `0xA95AB1D54ED7C88F` |
| `SET_PED_MOVE_RATE_OVERRIDE` | `0x5AF5C62EF7A407F0` |
| `SET_EVERYONE_IGNORE_PLAYER` | `0x76DA47ADCB9CF589` |
| `SET_MAX_WANTED_LEVEL` | `0x11DC91E6D75B42D3` |
| `SET_PED_ACCURACY` | `0xE2B62149851047A3` |
| `CLEAR_PED_BLOOD_DAMAGE` | `0x5A5BA7E8701DD98A` |
| `_RESTORE_PED_STAMINA` | `0x76405DE098A97F2F` |
| `_GET_PED_MAX_STAMINA` | `0x49EC11AA34BD501D` |
| `SET_ENTITY_COLLISION` | `0xF6BAC47309907DF6` |
| `SET_VEHICLE_ON_GROUND_PROPERLY` | `0xFE1F80AD8D9CCCDA` |
| `SET_VEHICLE_FORWARD_SPEED` | `0x60ED09180606D50B` |
| `MODIFY_VEHICLE_TOP_SPEED` | `0x8B353295CA526C73` |
| `SET_VEHICLE_ENGINE_ON` | `0x3465D18749B305EB` |
| `SET_VEHICLE_DOORS_LOCKED` | `0xF8A2AA2669087595` |
| `SET_VEHICLE_LIGHTS` | `0x6AD351829D60F5F1` |
| `SET_VEHICLE_FULLBEAM` | `0x9408EC238C9C66B2` |
| `SET_VEHICLE_INDICATOR_LIGHTS` | `0x1561A233A564614A` |
| `SET_VEHICLE_DIRT_LEVEL` | `0x116EA2F58A73CB9F` |
| `SET_VEHICLE_ALARM` | `0xAF1B44ADE11A2AB3` |
| `SET_VEHICLE_UNDRIVEABLE` | `0x8EC5D56B9177B454` |
| `SET_PED_CAN_BE_KNOCKED_OFF_VEHICLE` | `0xE4B883B7859ACA96` |
| `SET_PED_INTO_VEHICLE` | `0x61E3F9C208A4F29D` |
| `GET_CLOSEST_VEHICLE` | `0xC9BAE7E4AD0BA2FC` |
| `SET_GRAVITY_LEVEL` | `0x469B4D7149A5CD26` |
| `SET_TIME_SCALE` | `0xAF7AB7A9697D509F` |
| `SET_STUNT_JUMPS_CAN_TRIGGER` | `0x58B086DFD377A745` |
| `CLEAR_AREA` | `0x15882A4EC477D569` |
| `ADD_EXPLOSION` | `0x6256DACF8290A709` |
| `SET_PED_DENSITY_MULTIPLIER_THIS_FRAME` | `0x20E10293D13ADD21` |
| `_SET_AMBIENT_PED_DENSITY_MULTIPLIER_THIS_FRAME` | `0x1DF591DA54F2AAC0` |
| `SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME` | `0x5E3FC76785AA9EBC` |
| `_GET_WAYPOINT_COORDS` | `0x3C0878C4D64CF2F8` |
| `SET_PED_INFINITE_AMMO_CLIP` | `0x494358BE0455E1F9` |
| `STAT_ID_GET_INT` | `0x37FD10C1898043D5` |
| `STAT_ID_IS_VALID` | `0xE368BC003B701E68` |
| `_INVENTORY_GET_INVENTORY_ID_FROM_PED` | `0x5C09919CEC2DCB5D` |
| `_INVENTORY_GET_INVENTORY_ITEM_COUNT_WITH_ITEMID` | `0x0368842118780FA2` |
| `INVENTORY_GET_INVENTORY_ITEM` | `0x3B546F7668FF1710` |
| `_INVENTORY_GET_FULL_INVENTORY_ITEM_DATA` | `0x4FC0409EFDA5E4E0` |
| `_INVENTORY_GET_INVENTORY_ITEM_CHILD` | `0xD4C7C4BB3265B7A0` |
| `SET_ENTITY_VELOCITY` | `0x91692E90E3664484` |
| `SET_CURRENT_PED_WEAPON` | `0xAB6883F352096D4D` |

## Caveats

- A money increase is reported as successful only when the ped-money getter
  and one combined-balance stat both verify the requested change. On any
  mismatch the action attempts to restore the previous ped amount; if the
  rollback itself cannot be verified, the footer and log say to check the
  balance.
- **No tracking on cars** turns off lock-on/targeting for the car the player
  is in (`SET_VEHICLE_CAN_BE_TARGETTED` false). It does not touch the police
  wanted system; "Police ignore you" on the Player page does that.
- Setting the time while the title is still loading crashed it (mandy's run
  d197): set the time only once in the world. The update step may not run in
  menus or cutscenes, so an action queued there waits until it does.
- The ped's `+0x70` position is relative to the title's own origin, not world
  coordinates; teleports use the native's world coordinates.
- Vehicle switches need the player to be in a car; before that the footer says
  "NOT IN A VEHICLE".
- **The spawner is not implemented.** Vehicle/plane/boat spawn by model needs
  the async create natives, 64-bit model keys, a pinned script task and a
  synthesised vehicle wrapper; none of that is in this DLL, so the Spawn page
  keeps the game's nine cheats only and the Settings readout says
  "off (unverified)". `VICTORY_SPAWN=1` changes that readout and nothing else.
  The same is true of object and ped spawning.
- Weapon rows only *select* a weapon the ped owns; there is no give-weapon,
  ammo, body armour, vehicle mod or colour support, no blob enumeration, no
  HUD hiding and no wanted setter beyond the slider. Those are absent rather
  than guessed at.
- Companion/bodyguard spawning and wardrobe editing are not implemented.
  Viper's examples depend on its own engine command and task context; this
  standalone DLL has no verified equivalent, so those game calls are not
  attempted.
- Ped density is applied every frame while it is not 1.0; the native only
  lasts a frame, and the per-frame call goes through the title's deferred
  queue like everything else, so it is best-effort, not a hard guarantee.
- All of the new switches and sliders compile and pass the unit tests, but
  only an in-game run can confirm the game accepts them; the hashes are
  NativeDB values for build `1794606036`, not calls verified in a session.
- **Weapon selection and super jump are new and unverified.** A weapon row
  only switches to a weapon the ped already owns; the ids are joaat of the
  GTA-style weapon names. Super jump is a velocity impulse, not a jump-height
  setting, and can behave differently in interiors or while in a vehicle.
- **Flight is unverified in-game and does not disable gravity.** It writes the
  player's velocity each update using the existing resolved velocity native;
  expect falling or other physics effects, especially when flight is toggled
  off or the player is in a vehicle.
- "No collision" is not full no-clip: the player can fall through geometry,
  but there is no per-frame fly controller. The velocity and coordinates the
  presets and panic reset touch are all game-owned values.
- The log now stamps lines with UTC `HH:MM:SS` and rotates to `mod-menu.log.old`
  past 1 MB; the diagnostics page reads the last line of the same file.

Deliberately NOT included: aimbot, triggerbot, ESP, wallhack, aim-assist or any
target-lock automation, at any depth. Spawn by model name is not here either
(it needs the shared spawn function and a model-name hash).

## Build

```powershell
cargo build --release --locked
```

The DLL is `target\release\victory_mod_menu.dll`. Run `install-menu.cmd` from
the project root: it backs up the installed DLL, copies the new one, and if the
game is holding the file it stages `victory_mod_menu.next.dll` instead and
says to rename it once the game is closed. The same can be done by hand:
copy it to `victory\mods\`.

## Tests

```powershell
cargo test
```

Unit tests cover the page model, the painter in all four swap-chain formats,
a per-page layout snapshot (each page paints deterministically and the pages
are not all one image), the action payload round trip (including the cheat
probe), the config round trip and joaat values. `tests/dll_smoke.rs` loads the
release DLL into a test process, checks the DXGI/D3D12 hooks install, attaches
the real cached title image and checks the start summary, then presents through
a real swap chain and resizes it.

To look at the panel without the game, write a BMP preview:

```powershell
$env:VICTORY_MENU_PREVIEW = "preview.bmp"
cargo test preview -- --ignored
```

## Sources

- Game code addresses and native-finding method: ProjectLeonida/mandy
  (public). Native hashes: modpapi/scripthook-vi NativeDB (CC BY 4.0);
  handler shape: kylepelham/El1xr (GPL-3.0).
- Look and layout reference: tshadofr/Leila patch 0018 (read, reimplemented).
- License: GPL-3.0-or-later, same as the tree.
