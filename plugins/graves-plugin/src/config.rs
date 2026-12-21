//! `config.json`, with the keys, nesting and defaults of UniversalGraves 3.13.0 (`Config.java`).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CONFIG_VERSION: i32 = 4;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(rename = "_comment")]
    pub comment: String,
    pub config_version: i32,
    pub protection: Protection,
    pub interactions: Interactions,
    pub storage: Storage,
    pub placement: Placement,
    pub teleportation: Teleportation,
    pub model: Model,
    pub ui: Ui,
    pub text: Texts,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            comment: "Before changing anything, see https://github.com/Patbox/UniversalGraves#configuration".into(),
            config_version: CONFIG_VERSION,
            protection: Protection::default(),
            interactions: Interactions::default(),
            storage: Storage::default(),
            placement: Placement::default(),
            teleportation: Teleportation::default(),
            model: Model::default(),
            ui: Ui::default(),
            text: Texts::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Protection {
    pub non_owner_protection_time: i32,
    pub self_destruction_time: i32,
    pub drop_items_on_expiration: bool,
    pub attackers_bypass_protection: bool,
    pub use_real_time: bool,
}

impl Default for Protection {
    fn default() -> Self {
        Self {
            non_owner_protection_time: 900,
            self_destruction_time: -1,
            drop_items_on_expiration: true,
            attackers_bypass_protection: false,
            use_real_time: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Interactions {
    pub unlocking_cost: Cost,
    pub give_death_compass: bool,
    pub enable_use_death_compass_to_open_gui: bool,
    pub enable_click_to_open_gui: bool,
    pub shift_and_use_quick_pickup: bool,
    pub break_quick_pickup: bool,
    pub allow_remote_protection_removal: bool,
    pub allow_remote_breaking: bool,
    pub allow_remote_unlocking: bool,
}

impl Default for Interactions {
    fn default() -> Self {
        Self {
            unlocking_cost: Cost::new("free", 0),
            give_death_compass: true,
            enable_use_death_compass_to_open_gui: true,
            enable_click_to_open_gui: true,
            shift_and_use_quick_pickup: true,
            break_quick_pickup: true,
            allow_remote_protection_removal: true,
            allow_remote_breaking: true,
            allow_remote_unlocking: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Storage {
    pub experience_type: String,
    #[serde(rename = "experience_percent:setting_value")]
    pub experience_percent_setting_value: f64,
    pub can_store_only_xp: bool,
    pub alternative_experience_entity: bool,
    pub blocked_enchantments: BTreeSet<String>,
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            experience_type: "percent_points".into(),
            experience_percent_setting_value: 100.0,
            can_store_only_xp: false,
            alternative_experience_entity: false,
            blocked_enchantments: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    pub player_grave_limit: i32,
    pub replace_any_block: bool,
    pub max_distance_from_source_location: i32,
    pub shift_location_on_failure: bool,
    pub max_shift_tries: i32,
    pub max_shift_distance: i32,
    pub generate_on_top_of_fluids: bool,
    pub generate_on_ground: bool,
    pub create_gravestone_after_emptying: bool,
    pub restore_replaced_block_after_player_breaking: bool,
    pub move_inside_world_border: bool,
    pub actively_move_inside_world_border: bool,
    pub cancel_creation_for_damage_types: BTreeMap<String, String>,
    pub cancel_creation_for_ignored_attacker_types: BTreeMap<String, String>,
    pub blocking_predicates: Vec<PredicateBlocker>,
    pub block_in_protected_area: BTreeMap<String, bool>,
    pub blacklisted_worlds: BTreeSet<String>,
    pub blacklisted_areas: BTreeMap<String, Vec<Arena>>,
    pub creation_default_failure_text: String,
    pub creation_claim_failure_text: String,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            player_grave_limit: -1,
            replace_any_block: false,
            max_distance_from_source_location: 8,
            shift_location_on_failure: true,
            max_shift_tries: 5,
            max_shift_distance: 40,
            generate_on_top_of_fluids: false,
            generate_on_ground: false,
            create_gravestone_after_emptying: false,
            restore_replaced_block_after_player_breaking: true,
            move_inside_world_border: true,
            actively_move_inside_world_border: false,
            cancel_creation_for_damage_types: BTreeMap::new(),
            cancel_creation_for_ignored_attacker_types: BTreeMap::new(),
            blocking_predicates: Vec::new(),
            block_in_protected_area: BTreeMap::new(),
            blacklisted_worlds: BTreeSet::new(),
            blacklisted_areas: BTreeMap::new(),
            creation_default_failure_text: "<red><lang:'text.graves.creation_failed':'<gold>${position}':'<yellow>${world}'>".into(),
            creation_claim_failure_text: "<red><lang:'text.graves.creation_failed_claim':'<gold>${position}':'<yellow>${world}'>".into(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PredicateBlocker {
    pub require: Value,
    pub message: String,
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Arena {
    pub x1: i32,
    pub y1: i32,
    pub z1: i32,
    pub x2: i32,
    pub y2: i32,
    pub z2: i32,
}

impl Arena {
    pub const fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        self.x1 < x && self.x2 > x && self.y1 < y && self.y2 > y && self.z1 < z && self.z2 > z
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Teleportation {
    pub cost: Cost,
    pub required_time: i32,
    pub y_offset: f64,
    pub invincibility_time: i32,
    pub allow_movement_while_waiting: bool,
    pub text: TeleportTexts,
}

impl Default for Teleportation {
    fn default() -> Self {
        Self {
            cost: Cost::new("creative", 1),
            required_time: 5,
            y_offset: 1.0,
            invincibility_time: 2,
            allow_movement_while_waiting: false,
            text: TeleportTexts::default(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TeleportTexts {
    pub timer: String,
    pub timer_allow_moving: String,
    pub location: String,
    pub canceled: String,
}

impl Default for TeleportTexts {
    fn default() -> Self {
        Self {
            timer: "<lang:'text.graves.teleport.teleport_timer':'${time}'>".into(),
            timer_allow_moving: "<lang:'text.graves.teleport.teleport_timer_moving':'${time}'>"
                .into(),
            location: "<lang:'text.graves.teleport.teleport_location':'${position}'>".into(),
            canceled: "<red><lang:'text.graves.teleport.teleport_cancelled'>".into(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Model {
    pub default: String,
    pub alternative: Vec<CheckedModel>,
    pub hide_f3_debug_lines: bool,
    pub gravestone_item_base: Value,
    pub gravestone_item_nbt: Value,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            default: "default".into(),
            alternative: Vec::new(),
            hide_f3_debug_lines: true,
            gravestone_item_base: Value::String("minecraft:skeleton_skull".into()),
            gravestone_item_nbt: Value::Object(serde_json::Map::new()),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckedModel {
    pub require: Value,
    pub model: String,
}

impl Default for CheckedModel {
    fn default() -> Self {
        Self {
            require: Value::Null,
            model: "default".into(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Variant<T> {
    pub base: T,
    pub alt: T,
}

impl<T> Variant<T> {
    pub const fn get(&self, active: bool) -> &T {
        if active { &self.base } else { &self.alt }
    }
}

/// `{ "icon": item, "text": line | [lines] }`.
#[derive(Clone, Serialize, Deserialize)]
pub struct Icon {
    pub icon: Value,
    pub text: Value,
}

impl Icon {
    fn new(icon: &str, lines: &[&str]) -> Self {
        let text = if lines.len() == 1 {
            Value::String(lines[0].into())
        } else {
            Value::Array(lines.iter().map(|l| Value::String((*l).into())).collect())
        };
        Self {
            icon: Value::String(icon.into()),
            text,
        }
    }

    pub fn lines(&self) -> Vec<String> {
        match &self.text {
            Value::Array(list) => list
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            Value::String(s) => vec![s.clone()],
            _ => Vec::new(),
        }
    }
}

/// Texture-backed buttons (previous page, remove protection and so on) are resource pack
/// models in the mod; a vanilla item stands in for them.
fn textured(item: &str, lines: &[&str]) -> Icon {
    Icon::new(item, lines)
}

fn variant(base: Icon, alt: Icon) -> Variant<Icon> {
    Variant { base, alt }
}

fn protected_lines(name: bool) -> Vec<&'static str> {
    let mut lines = Vec::new();
    lines.push(if name {
        "<dark_gray>[<white>${player}</>]</> ${position} <gray>(${world})"
    } else {
        "${position} <gray>(${world})"
    });
    lines.push("<yellow>${death_cause}");
    lines.push("<gray><lang:'text.graves.items_xp':'<white>${item_count}':'<white>${xp}'>");
    lines
}

fn grave_icon(item: &str, name: bool, protected: bool) -> Icon {
    let mut lines = protected_lines(name);
    lines.push(if protected {
        "<blue><lang:'text.graves.protected_time':'<white>${protection_time}'>"
    } else {
        "<blue><lang:'text.graves.not_protected'>"
    });
    lines.push("<red><lang:'text.graves.break_time':'<white>${break_time}'>");
    Icon::new(item, &lines)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    pub title: String,
    pub admin_title: String,
    pub list_grave_icon: Variant<Icon>,
    pub admin_list_grave_icon: Variant<Icon>,
    pub grave_info: Variant<Icon>,
    pub unlock_grave: Variant<Icon>,
    pub previous_button: Variant<Icon>,
    pub next_button: Variant<Icon>,
    pub remove_protection_button: Variant<Icon>,
    pub break_grave_button: Variant<Icon>,
    pub quick_pickup_button: Icon,
    pub fetch_button: Variant<Icon>,
    pub teleport_button: Variant<Icon>,
    pub back_button: Icon,
    pub bar: Icon,
}

impl Default for Ui {
    fn default() -> Self {
        let confirm = |name: &str| {
            Icon::new(
                "minecraft:barrier",
                &[
                    name,
                    "<dark_red><bold><lang:'text.graves.gui.cant_reverse'>",
                    "",
                    "<white><lang:'text.graves.gui.click_to_confirm'>",
                ],
            )
        };
        Self {
            title: "<lang:'text.graves.players_grave':'${player}'>".into(),
            admin_title: "<lang:'text.graves.admin_graves'>".into(),
            list_grave_icon: variant(
                grave_icon("minecraft:chest", false, true),
                grave_icon("minecraft:trapped_chest", false, false),
            ),
            admin_list_grave_icon: variant(
                grave_icon("minecraft:chest", true, true),
                grave_icon("minecraft:trapped_chest", true, false),
            ),
            grave_info: variant(
                grave_icon("minecraft:oak_sign", false, true),
                grave_icon("minecraft:oak_sign", false, false),
            ),
            unlock_grave: variant(
                Icon::new(
                    "minecraft:gold_ingot",
                    &[
                        "<#ffd257><lang:'text.graves.gui.unlock_grave'>",
                        "<white><lang:'text.graves.gui.cost'> <#cfcfcf>${cost}",
                    ],
                ),
                Icon::new(
                    "minecraft:gold_ingot",
                    &[
                        "<dark_gray><lang:'text.graves.gui.unlock_grave'>",
                        "<white><lang:'text.graves.gui.cost'> <#cfcfcf>${cost} <gray>(<red><lang:'text.graves.gui.cost.not_enough'></red>)",
                    ],
                ),
            ),
            previous_button: variant(
                textured(
                    "minecraft:arrow",
                    &["<lang:'text.graves.gui.previous_page'>"],
                ),
                textured(
                    "minecraft:gray_dye",
                    &["<dark_gray><lang:'text.graves.gui.previous_page'>"],
                ),
            ),
            next_button: variant(
                textured("minecraft:arrow", &["<lang:'text.graves.gui.next_page'>"]),
                textured(
                    "minecraft:gray_dye",
                    &["<dark_gray><lang:'text.graves.gui.next_page'>"],
                ),
            ),
            remove_protection_button: variant(
                Icon::new(
                    "minecraft:iron_door",
                    &["<red><lang:'text.graves.gui.remove_protection'>"],
                ),
                confirm("<red><lang:'text.graves.gui.remove_protection'>"),
            ),
            break_grave_button: variant(
                Icon::new(
                    "minecraft:tnt",
                    &["<red><lang:'text.graves.gui.break_grave'>"],
                ),
                confirm("<red><lang:'text.graves.gui.break_grave'>"),
            ),
            quick_pickup_button: Icon::new(
                "minecraft:hopper",
                &["<red><lang:'text.graves.gui.quick_pickup'>"],
            ),
            fetch_button: variant(
                Icon::new(
                    "minecraft:lead",
                    &["<yellow><lang:'text.graves.gui.fetch'>"],
                ),
                Icon::new(
                    "minecraft:lead",
                    &["<yellow><lang:'text.graves.gui.fetch'>"],
                ),
            ),
            teleport_button: variant(
                Icon::new(
                    "minecraft:ender_pearl",
                    &[
                        "<#ff69b4><lang:'text.graves.gui.teleport'>",
                        "<white><lang:'text.graves.gui.cost'> <#cfcfcf>${cost}",
                    ],
                ),
                Icon::new(
                    "minecraft:ender_pearl",
                    &[
                        "<dark_gray><lang:'text.graves.gui.teleport'>",
                        "<white><lang:'text.graves.gui.cost'> <#cfcfcf>${cost} <gray>(<red><lang:'text.graves.gui.cost.not_enough'></red>)",
                    ],
                ),
            ),
            back_button: Icon::new(
                "minecraft:structure_void",
                &["<red><lang:'text.graves.gui.quick_pickup'>"],
            ),
            bar: Icon::new("minecraft:white_stained_glass_pane", &[""]),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Texts {
    pub grave_created: String,
    pub protection_ended: String,
    pub grave_expired: String,
    pub grave_broken: String,
    pub grave_access_payment_no_access: String,
    pub grave_payment_accepted: String,
    pub grave_payment_failed: String,
    pub years_suffix: String,
    pub days_suffix: String,
    pub hours_suffix: String,
    pub minutes_suffix: String,
    pub seconds_suffix: String,
    pub infinity: String,
    pub date_format: String,
    pub world_names: BTreeMap<String, String>,
}

impl Default for Texts {
    fn default() -> Self {
        Self {
            grave_created: "<white><lang:'text.graves.created_at':'<yellow>${position}':'<gray>${world}':'<red>${break_time}'>".into(),
            protection_ended: "<red><lang:'text.graves.no_longer_protected':'<gold>${position}':'<white>${world}':'<yellow>${item_count}'>".into(),
            grave_expired: "<red><lang:'text.graves.expired':'<gold>${position}':'<white>${world}':'<yellow>${item_count}'>".into(),
            grave_broken: "<gray><lang:'text.graves.somebody_broke':'<white>${position}':'<white>${world}':'<white>${item_count}'>".into(),
            grave_access_payment_no_access: "<red><lang:'text.graves.grave_unlock_payment.no_access'>".into(),
            grave_payment_accepted: "<white><lang:'text.graves.grave_unlock_payment.accepted'>".into(),
            grave_payment_failed: "<red><lang:'text.graves.grave_unlock_payment.failed':'<yellow>${cost}'>".into(),
            years_suffix: "y".into(),
            days_suffix: "d".into(),
            hours_suffix: "h".into(),
            minutes_suffix: "m".into(),
            seconds_suffix: "s".into(),
            infinity: "∞".into(),
            date_format: "dd.MM.yyyy, HH:mm".into(),
            world_names: BTreeMap::new(),
        }
    }
}

/// `GenericCost`: `{ "type": free|creative|level|item, "input": item, "count": n }`.
#[derive(Clone, Serialize, Deserialize)]
pub struct Cost {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default = "one")]
    pub count: i32,
}

const fn one() -> i32 {
    1
}

impl Cost {
    pub fn new(kind: &str, count: i32) -> Self {
        Self {
            kind: kind.into(),
            input: None,
            count,
        }
    }

    pub fn is_free(&self) -> bool {
        self.kind == "free"
    }
}

impl Config {
    /// `Config.getFormattedTime`.
    pub fn formatted_time(&self, time: i64) -> String {
        if time < 0 {
            return format!("0{}", self.text.seconds_suffix);
        }
        let seconds = time % 60;
        let minutes = (time / 60) % 60;
        let hours = (time / 3600) % 24;
        let days = time / 86400 % 365;
        let years = time / (86400 * 365);
        let mut out = String::new();
        if years > 0 {
            out.push_str(&format!("{years}{}", self.text.years_suffix));
        }
        if days > 0 {
            out.push_str(&format!("{days}{}", self.text.days_suffix));
        }
        if hours > 0 {
            out.push_str(&format!("{hours}{}", self.text.hours_suffix));
        }
        if minutes > 0 {
            out.push_str(&format!("{minutes}{}", self.text.minutes_suffix));
        }
        if seconds > 0 || time <= 0 {
            out.push_str(&format!("{seconds}{}", self.text.seconds_suffix));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_time_matches_the_mod() {
        let config = Config::default();
        assert_eq!(config.formatted_time(900), "15m");
        assert_eq!(config.formatted_time(3661), "1h1m1s");
        assert_eq!(config.formatted_time(0), "0s");
        assert_eq!(config.formatted_time(-5), "0s");
    }

    #[test]
    fn default_config_round_trips() {
        let json = serde_json::to_string(&Config::default()).unwrap_or_default();
        let back: Config = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(back.protection.non_owner_protection_time, 900);
        assert_eq!(back.placement.max_distance_from_source_location, 8);
    }
}
