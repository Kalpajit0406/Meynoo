//! Settings kept between runs, as a small `key=value` file at
//! `%LOCALAPPDATA%\victory\mod-menu.ini`.
//!
//! No dependency and no JSON: one line per setting, `#` comments, float
//! slots written as `x,y,z`. A file that does not parse falls back to the
//! defaults for the lines it cannot read, so a hand-edited file never stops
//! the menu.

use std::path::PathBuf;
use std::sync::Mutex;

/// How many teleport positions the menu keeps.
pub const SLOTS: usize = 5;
pub const CASH_INCREASE_MIN: u32 = 1_000;
pub const CASH_INCREASE_MAX: u32 = 100_000;
pub const CASH_INCREASE_STEP: u32 = 1_000;
pub const FLIGHT_SPEED_MIN: u32 = 2;
pub const FLIGHT_SPEED_MAX: u32 = 20;

/// A saved position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Everything kept between runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub spawn_distance: f32,
    pub spawn_inside: bool,
    pub spawn_invincible: bool,
    pub move_rate: f32,
    pub max_wanted: i32,
    pub accuracy: i32,
    pub gravity: i32,
    pub time_scale: f32,
    pub density: f32,
    pub flight_speed: u32,
    pub cash_increase: u32,
    /// The page the menu reopens on, as an index into the page list.
    pub last_page: usize,
    pub slot_names: [String; SLOTS],
    pub slots: [Option<Slot>; SLOTS],
}

impl Default for Config {
    fn default() -> Self {
        Config {
            spawn_distance: 5.0,
            spawn_inside: false,
            spawn_invincible: true,
            move_rate: 1.0,
            max_wanted: 5,
            accuracy: 50,
            gravity: 0,
            time_scale: 1.0,
            density: 1.0,
            flight_speed: 8,
            cash_increase: CASH_INCREASE_MIN,
            last_page: 0,
            slot_names: std::array::from_fn(default_slot_name),
            slots: [None; SLOTS],
        }
    }
}

fn default_slot_name(index: usize) -> String {
    format!("Slot {}", index + 1)
}

fn parse_slot_name(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 20
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '-' | '_'))
    {
        return None;
    }
    Some(value.to_owned())
}

impl Config {
    /// The spawn distance in the menu's three steps, clamped to them.
    pub fn spawn_step(&self) -> usize {
        match self.spawn_distance {
            d if d <= 5.5 => 0,
            d if d <= 25.5 => 1,
            _ => 2,
        }
    }
}

/// Where the settings live.
pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("victory").join("mod-menu.ini"))
}

/// What a settings file says.
fn parse(text: &str) -> Config {
    let mut config = Config::default();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "spawn_distance" => {
                if let Ok(v) = value.parse::<f32>() {
                    config.spawn_distance = v.clamp(5.0, 50.0);
                }
            }
            "spawn_inside" => config.spawn_inside = value == "1" || value == "true",
            "spawn_invincible" => config.spawn_invincible = value == "1" || value == "true",
            "move_rate" => {
                if let Ok(v) = value.parse::<f32>() {
                    config.move_rate = v.clamp(1.0, 2.0);
                }
            }
            "max_wanted" => {
                if let Ok(v) = value.parse::<i32>() {
                    config.max_wanted = v.clamp(0, 5);
                }
            }
            "accuracy" => {
                if let Ok(v) = value.parse::<i32>() {
                    config.accuracy = v.clamp(0, 100);
                }
            }
            "gravity" => {
                if let Ok(v) = value.parse::<i32>() {
                    config.gravity = v.clamp(0, 3);
                }
            }
            "time_scale" => {
                if let Ok(v) = value.parse::<f32>() {
                    config.time_scale = v.clamp(0.5, 2.0);
                }
            }
            "density" => {
                if let Ok(v) = value.parse::<f32>() {
                    config.density = v.clamp(0.0, 1.0);
                }
            }
            "flight_speed" => {
                if let Ok(v) = value.parse::<u32>() {
                    config.flight_speed = v.clamp(FLIGHT_SPEED_MIN, FLIGHT_SPEED_MAX);
                }
            }
            "cash_increase" => {
                if let Ok(v) = value.parse::<u32>() {
                    config.cash_increase = normalize_cash_increase(v);
                }
            }
            "last_page" => {
                if let Ok(v) = value.parse::<usize>() {
                    config.last_page = v;
                }
            }
            _ => {
                if let Some(index) = key
                    .strip_prefix("slot")
                    .and_then(|suffix| suffix.strip_suffix("_name"))
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|index| (1..=SLOTS).contains(index))
                {
                    if let Some(name) = parse_slot_name(value) {
                        config.slot_names[index - 1] = name;
                    }
                } else if let Some(index) = key
                    .strip_prefix("slot")
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|index| (1..=SLOTS).contains(index))
                {
                    config.slots[index - 1] = parse_slot(value);
                }
            }
        }
    }
    config
}

fn parse_slot(value: &str) -> Option<Slot> {
    let mut parts = value.split(',');
    let x = parts.next()?.trim().parse::<f32>().ok()?;
    let y = parts.next()?.trim().parse::<f32>().ok()?;
    let z = parts.next()?.trim().parse::<f32>().ok()?;
    if [x, y, z].iter().all(|v| v.is_finite()) {
        Some(Slot { x, y, z })
    } else {
        None
    }
}

fn normalize_cash_increase(value: u32) -> u32 {
    (value.clamp(CASH_INCREASE_MIN, CASH_INCREASE_MAX) / CASH_INCREASE_STEP) * CASH_INCREASE_STEP
}

pub fn step_cash_increase(current: u32, steps: isize) -> u32 {
    let current = i64::from(normalize_cash_increase(current));
    let delta = (steps as i64).saturating_mul(i64::from(CASH_INCREASE_STEP));
    current
        .saturating_add(delta)
        .clamp(i64::from(CASH_INCREASE_MIN), i64::from(CASH_INCREASE_MAX)) as u32
}

pub fn step_flight_speed(current: u32, steps: isize) -> u32 {
    let current = i64::from(current.clamp(FLIGHT_SPEED_MIN, FLIGHT_SPEED_MAX));
    current
        .saturating_add(steps as i64)
        .clamp(i64::from(FLIGHT_SPEED_MIN), i64::from(FLIGHT_SPEED_MAX)) as u32
}

/// The whole file for a config.
fn render(config: &Config) -> String {
    let mut out = String::from("# VIctory mod menu settings\n");
    out.push_str(&format!("spawn_distance={:.1}\n", config.spawn_distance));
    out.push_str(&format!("spawn_inside={}\n", u8::from(config.spawn_inside)));
    out.push_str(&format!(
        "spawn_invincible={}\n",
        u8::from(config.spawn_invincible)
    ));
    out.push_str(&format!("move_rate={:.2}\n", config.move_rate));
    out.push_str(&format!("max_wanted={}\n", config.max_wanted));
    out.push_str(&format!("accuracy={}\n", config.accuracy));
    out.push_str(&format!("gravity={}\n", config.gravity));
    out.push_str(&format!("time_scale={:.2}\n", config.time_scale));
    out.push_str(&format!("density={:.2}\n", config.density));
    out.push_str(&format!("flight_speed={}\n", config.flight_speed));
    out.push_str(&format!("cash_increase={}\n", config.cash_increase));
    out.push_str(&format!("last_page={}\n", config.last_page));
    for (i, name) in config.slot_names.iter().enumerate() {
        out.push_str(&format!("slot{}_name={}\n", i + 1, name));
    }
    for (i, slot) in config.slots.iter().enumerate() {
        if let Some(slot) = slot {
            out.push_str(&format!(
                "slot{}={:.2},{:.2},{:.2}\n",
                i + 1,
                slot.x,
                slot.y,
                slot.z
            ));
        }
    }
    out
}

static CACHE: Mutex<Option<Config>> = Mutex::new(None);

fn load() -> Config {
    let Some(path) = path() else {
        return Config::default();
    };
    std::fs::read_to_string(path)
        .map(|text| parse(&text))
        .unwrap_or_default()
}

fn store(config: &Config) {
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, render(config));
}

/// The settings now (loaded from disk once).
pub fn get() -> Config {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.get_or_insert_with(load).clone()
}

/// Changes the settings, writes them, and gives the result.
pub fn update(change: impl FnOnce(&mut Config)) -> Config {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let config = cache.get_or_insert_with(load);
    change(config);
    let config = config.clone();
    store(&config);
    config
}

/// Back to the defaults, and writes them.
pub fn reset() -> Config {
    let config = Config::default();
    store(&config);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *cache = Some(config.clone());
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_survives_a_render_and_parse() {
        let mut config = Config::default();
        config.spawn_distance = 25.0;
        config.spawn_inside = true;
        config.gravity = 3;
        config.density = 0.25;
        config.flight_speed = 14;
        config.cash_increase = 25_000;
        config.slot_names[2] = "Beach House".to_owned();
        config.slots[2] = Some(Slot {
            x: 1.5,
            y: -2.0,
            z: 33.25,
        });
        assert_eq!(parse(&render(&config)), config);
    }

    #[test]
    fn a_hand_edited_file_keeps_the_lines_it_can_read() {
        let config = parse(
            "spawn_distance=100\nmove_rate=nope\n# comment\nslot1=1,2,3\nslot1_name=Home Base\n",
        );
        assert_eq!(config.spawn_distance, 50.0);
        assert_eq!(config.move_rate, 1.0);
        assert_eq!(config.slot_names[0], "Home Base");
        assert_eq!(
            config.slots[0],
            Some(Slot {
                x: 1.0,
                y: 2.0,
                z: 3.0
            })
        );
    }

    #[test]
    fn unnamed_legacy_slots_get_defaults_and_bad_names_are_ignored() {
        let config = parse("slot1=1,2,3\nslot1_name=Bad!name\nslot2_name=\n");
        assert_eq!(config.slot_names[0], "Slot 1");
        assert_eq!(config.slot_names[1], "Slot 2");
        assert_eq!(
            config.slots[0],
            Some(Slot {
                x: 1.0,
                y: 2.0,
                z: 3.0
            })
        );
    }

    #[test]
    fn unknown_keys_and_broken_slots_are_ignored() {
        let config = parse("hat=1\nslot9=1,2,3\nslot1=1,2\n");
        assert_eq!(config, Config::default());
    }

    #[test]
    fn the_spawn_step_maps_the_three_distances() {
        let mut config = Config::default();
        assert_eq!(config.spawn_step(), 0);
        config.spawn_distance = 25.0;
        assert_eq!(config.spawn_step(), 1);
        config.spawn_distance = 50.0;
        assert_eq!(config.spawn_step(), 2);
    }

    #[test]
    fn cash_increase_is_clamped_and_rounded_to_slider_steps() {
        assert_eq!(normalize_cash_increase(0), CASH_INCREASE_MIN);
        assert_eq!(normalize_cash_increase(1_750), 1_000);
        assert_eq!(normalize_cash_increase(99_999), 99_000);
        assert_eq!(normalize_cash_increase(u32::MAX), CASH_INCREASE_MAX);
        assert_eq!(
            parse("cash_increase=1500\n").cash_increase,
            CASH_INCREASE_MIN
        );
        assert_eq!(step_cash_increase(CASH_INCREASE_MIN, -1), CASH_INCREASE_MIN);
        assert_eq!(step_cash_increase(CASH_INCREASE_MAX, 1), CASH_INCREASE_MAX);
        assert_eq!(
            step_cash_increase(CASH_INCREASE_MIN, 1),
            CASH_INCREASE_MIN + CASH_INCREASE_STEP
        );
    }

    #[test]
    fn flight_speed_is_bounded_and_stepped() {
        assert_eq!(parse("flight_speed=999\n").flight_speed, FLIGHT_SPEED_MAX);
        assert_eq!(parse("flight_speed=bad\n").flight_speed, 8);
        assert_eq!(step_flight_speed(FLIGHT_SPEED_MIN, -1), FLIGHT_SPEED_MIN);
        assert_eq!(step_flight_speed(FLIGHT_SPEED_MAX, 1), FLIGHT_SPEED_MAX);
        assert_eq!(step_flight_speed(8, 1), 9);
    }
}
