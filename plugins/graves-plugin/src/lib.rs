//! Server side port of UniversalGraves 3.13.0+26.3.
//!
//! The mod is server side only (its Polymer blocks, items and menus look like vanilla ones to
//! every client), so there is no protocol to mirror: this plugin keeps the same config keys, the
//! same data and the same rules, and shows a grave the way the mod does to a vanilla client, a
//! barrier with display entities on it.
//!
//! Differences that Pumpkin forces:
//! - A barrier cannot be mined in survival, so a grave is broken with a left click.
//! - The grave menu takes an item with a click instead of dragging it onto the cursor.
//! - Resource pack textures of the mod's buttons are replaced by vanilla items.
//! - Custom models in `models/` and the protection / claim mod integrations are not read.

mod components;
mod config;
mod text;

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use pumpkin_plugin_api::{
    Context, EntityType, Plugin, PluginMetadata, Screen, Server,
    command::{Arg, Command, CommandError, CommandNode, CommandSender, ConsumedArgs},
    commands::CommandHandler,
    common::{BlockPos, GameMode, NbtTag, NbtTree},
    data_components::DataComponent,
    display::{BillboardMode, DisplayEntityExt, ItemDisplayEntity, TextDisplayEntity},
    events::{
        BlockBreakEvent, EventHandler, EventPriority, EventRef, InventoryClickEvent,
        InventoryCloseEvent, PlayerDeathEvent, PlayerInteractEvent, PlayerJoinEvent,
        PlayerRespawnEvent, ServerTickEndEvent,
    },
    events_wit::InteractAction,
    gui::Gui,
    item_stack::ItemStack,
    permission::{self, PermissionLevel},
    player::Player,
    scheduler::schedule_delayed_task,
    text::TextComponent,
    wit::pumpkin::plugin::game_rules::GameRule,
    world::World,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{error, info, warn};

use config::{Config, Cost, Icon};

const PLUGIN_NAME: &str = "universal-graves";
const MAIN_SLOTS: u8 = 36;
/// Main inventory, armor and off hand slots of the player inventory.
const INVENTORY_SLOTS: u8 = 41;
/// `Inventory.INVENTORY_SIZE`: boots, leggings, chest plate and helmet follow the main slots.
const SLOT_BOOTS: i32 = 36;
const SLOT_LEGGINGS: i32 = 37;
const SLOT_CHESTPLATE: i32 = 38;
const SLOT_HELMET: i32 = 39;
const SLOT_OFFHAND: i32 = 40;
const PAGE_SIZE: usize = 36;
const TICKS_PER_SECOND: u64 = 20;
/// Blocks around a grave in which a player has its missing visuals put back.
const VISUALS_CHECK_RANGE: f64 = 48.0;
const COMPASS_ID: &str = "minecraft:compass";
const GRAVE_BLOCK: &str = "minecraft:barrier";
const RESPAWN_COMPASS_DELAY: u64 = 5;
const JOIN_COMPASS_DELAY: u64 = 10;
/// Tries to hand out compasses while the player is still being respawned.
const COMPASS_ATTEMPTS: u32 = 10;
const FLAGS_NOTIFY_ALL: &[&str] = &[];
/// Vanilla replaceable blocks of `universal_graves:replaceable`.
const REPLACEABLE: &[&str] = &[
    "minecraft:fire",
    "minecraft:soul_fire",
    "minecraft:snow",
    "minecraft:short_grass",
    "minecraft:tall_grass",
    "minecraft:seagrass",
    "minecraft:tall_seagrass",
    "minecraft:glow_lichen",
    "minecraft:moss_carpet",
    "minecraft:large_fern",
    "minecraft:fern",
    "minecraft:lava",
    "minecraft:water",
    "minecraft:dandelion",
    "minecraft:poppy",
    "minecraft:blue_orchid",
    "minecraft:allium",
    "minecraft:azure_bluet",
    "minecraft:red_tulip",
    "minecraft:orange_tulip",
    "minecraft:white_tulip",
    "minecraft:pink_tulip",
    "minecraft:oxeye_daisy",
    "minecraft:cornflower",
    "minecraft:lily_of_the_valley",
    "minecraft:sunflower",
    "minecraft:lilac",
    "minecraft:rose_bush",
    "minecraft:peony",
];

// ---------------------------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
struct StoredItem {
    id: String,
    count: u8,
    components: Vec<(String, Vec<u8>)>,
}

#[derive(Clone, Serialize, Deserialize)]
struct GraveItem {
    item: StoredItem,
    slot: i32,
}

#[derive(Clone, Serialize, Deserialize)]
struct Grave {
    id: u64,
    owner: String,
    owner_name: String,
    xp: i32,
    creation_time: i64,
    game_creation_time: i64,
    death_cause: String,
    minecraft_day: i64,
    world: String,
    dimension: String,
    pos: [i32; 3],
    allowed: Vec<String>,
    items: Vec<GraveItem>,
    protection_enabled: bool,
    require_payment: bool,
    replaced_block: String,
    model: String,
    entities: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct PlayerData {
    last_grave: Option<u64>,
    has_compass: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    graves: Vec<Grave>,
    next_id: u64,
    game_time: i64,
    players: HashMap<String, PlayerData>,
    /// Display entities of graves that were gone from their unloaded chunk when the grave was
    /// removed or rebuilt: (world, dimension, uuid).
    #[serde(default)]
    stale_visuals: HashSet<(String, String, String)>,
}

enum UiKind {
    List {
        target: String,
        target_name: String,
        modify: bool,
        fetch: bool,
        all: bool,
    },
    Grave {
        id: u64,
        modify: bool,
        fetch: bool,
        back: Option<Box<UiKind>>,
        confirm_protect: bool,
        confirm_fetch: bool,
    },
}

struct OpenUi {
    kind: UiKind,
    page: usize,
    opened: u64,
}

struct Teleport {
    player: String,
    world: String,
    dimension: String,
    target: (f64, f64, f64),
    start: (f64, f64, f64),
    ticks_left: i64,
    invulnerable_ticks: i64,
    arrived: bool,
}

#[derive(Default)]
struct State {
    saved: Saved,
    dirty: bool,
    tick: u64,
    uis: HashMap<String, OpenUi>,
    teleports: Vec<Teleport>,
    invulnerable: HashSet<String>,
    /// Graves whose compass a player carried when they died. They get those back on respawn.
    carried_compasses: HashMap<String, Vec<u64>>,
    /// Graves somebody is taking items from or moving. Those steps wait on the server, and
    /// another click in the meantime would see the same items again.
    busy: HashSet<u64>,
}

/// Marks a grave as busy until it is dropped.
struct GraveLock<'a> {
    shared: &'a Shared,
    id: u64,
}

impl Drop for GraveLock<'_> {
    fn drop(&mut self) {
        self.shared.state().busy.remove(&self.id);
    }
}

struct Shared {
    data_dir: PathBuf,
    config: Mutex<Config>,
    state: Mutex<State>,
}

impl Shared {
    fn config(&self) -> Config {
        self.config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `None` while something else is busy with this grave.
    fn lock_grave(&self, id: u64) -> Option<GraveLock<'_>> {
        let free = self.state().busy.insert(id);
        free.then(|| GraveLock { shared: self, id })
    }

    fn save(&self) {
        let json = {
            let mut state = self.state();
            state.dirty = false;
            serde_json::to_string(&state.saved)
        };
        match json {
            Ok(json) => {
                let path = self.data_dir.join("graves.json");
                let tmp = self.data_dir.join("graves.json.tmp");
                if fs::write(&tmp, json)
                    .and_then(|()| fs::rename(&tmp, &path))
                    .is_err()
                {
                    error!("Could not save graves.json");
                }
            }
            Err(error) => error!(%error, "Could not serialise the graves"),
        }
    }
}

fn load_config(data_dir: &Path) -> Config {
    let path = data_dir.join("config.json");
    let config = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Config>(&text).unwrap_or_else(|error| {
            warn!(%error, "config.json is invalid, using the defaults for this run");
            Config::default()
        }),
        Err(_) => Config::default(),
    };
    if let Ok(text) = serde_json::to_string_pretty(&config) {
        let _ = fs::write(&path, text);
    }
    config
}

fn load_saved(data_dir: &Path) -> Saved {
    let path = data_dir.join("graves.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Saved::default(),
        Err(error) => {
            error!(%error, "Could not read graves.json, starting without the stored graves");
            keep_broken(&path);
            return Saved::default();
        }
    };
    serde_json::from_str(&text).unwrap_or_else(|error| {
        error!(%error, "graves.json is invalid, starting without the stored graves");
        keep_broken(&path);
        Saved::default()
    })
}

/// Sets an unreadable graves.json aside, so the next save does not overwrite it.
fn keep_broken(path: &Path) {
    let kept = path.with_file_name(format!("graves.json.broken-{}", now_seconds()));
    match fs::rename(path, &kept) {
        Ok(()) => error!(path = %kept.display(), "The unreadable graves.json was kept"),
        Err(error) => error!(%error, "Could not set the unreadable graves.json aside"),
    }
}

// ---------------------------------------------------------------------------------------------
// Items
// ---------------------------------------------------------------------------------------------

fn component_name(component: DataComponent) -> Option<&'static str> {
    components::ALL
        .iter()
        .find(|(_, other)| *other == component)
        .map(|(name, _)| *name)
}

fn component_by_name(name: &str) -> Option<DataComponent> {
    components::ALL
        .iter()
        .find(|(other, _)| *other == name)
        .map(|(_, component)| *component)
}

async fn item_id(stack: &ItemStack) -> String {
    let key = stack.get_registry_key().await;
    if key.contains(':') {
        key
    } else {
        format!("minecraft:{key}")
    }
}

async fn store_item(stack: &ItemStack) -> Option<StoredItem> {
    let components = stack
        .get_components()
        .await
        .into_iter()
        .map(|value| component_name(value.component).map(|name| (name.to_string(), value.value)))
        .collect::<Option<Vec<_>>>()?;
    Some(StoredItem {
        id: item_id(stack).await,
        count: stack.get_count().await,
        components,
    })
}

async fn restore_item(item: &StoredItem) -> ItemStack {
    let stack = ItemStack::new(&item.id, item.count);
    for (name, value) in &item.components {
        match component_by_name(name) {
            Some(component) => stack.set_component(component, value.to_vec()).await,
            None => warn!(item = %item.id, component = %name, "Unknown stored item component"),
        }
    }
    stack
}

async fn is_empty(stack: &Option<ItemStack>) -> bool {
    match stack {
        Some(stack) => stack.get_count().await == 0 || item_id(stack).await == "minecraft:air",
        None => true,
    }
}

/// Item of a config value: `"minecraft:chest"` or `{ "id": .., "count": .. }`.
fn config_item(value: &Value) -> ItemStack {
    match value {
        Value::String(id) => ItemStack::new(id, 1),
        Value::Object(map) => {
            let id = map
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("minecraft:stone");
            let count = map.get("count").and_then(Value::as_u64).unwrap_or(1);
            ItemStack::new(id, u8::try_from(count).unwrap_or(1))
        }
        _ => ItemStack::new("minecraft:stone", 1),
    }
}

// ---------------------------------------------------------------------------------------------
// Time, text and placeholders
// ---------------------------------------------------------------------------------------------

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

fn parse_uuid(text: &str) -> Option<pumpkin_plugin_api::wit::pumpkin::plugin::uuid::Uuid> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    let high = u64::from_str_radix(&hex[..16], 16).ok()?;
    let low = u64::from_str_radix(&hex[16..], 16).ok()?;
    Some(pumpkin_plugin_api::wit::pumpkin::plugin::uuid::Uuid { high, low })
}

fn world_name_text(config: &Config, world: &str, dimension: &str) -> String {
    let key = if world.is_empty() || world == "world" {
        dimension.to_string()
    } else {
        format!("minecraft:{world}")
    };
    if let Some(name) = config.text.world_names.get(&key) {
        return text::render(name, &HashMap::new());
    }
    let path = key.rsplit(':').next().unwrap_or(&key);
    path.split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl Grave {
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn time_left(&self, config: &Config, game_time: i64, duration: i32) -> i64 {
        if config.protection.use_real_time {
            self.creation_time + i64::from(duration) - now_seconds()
        } else {
            self.game_creation_time + i64::from(duration) - game_time
        }
    }

    fn should_naturally_break(&self, config: &Config, game_time: i64) -> bool {
        let time = config.protection.self_destruction_time;
        time > -1 && self.time_left(config, game_time, time) <= 0
    }

    fn is_time_protected(&self, config: &Config, game_time: i64) -> bool {
        let time = config.protection.non_owner_protection_time;
        if time > -1 && time != 0 {
            self.time_left(config, game_time, time) > 0
        } else {
            time != 0
        }
    }

    fn is_protected(&self, config: &Config, game_time: i64) -> bool {
        self.is_time_protected(config, game_time) && self.protection_enabled
    }

    fn has_access(&self, config: &Config, game_time: i64, player: &str) -> bool {
        !self.is_protected(config, game_time)
            || self.owner == player
            || self.allowed.iter().any(|id| id == player)
    }

    async fn placeholders(&self, config: &Config, game_time: i64) -> HashMap<String, String> {
        let protection = config.protection.non_owner_protection_time;
        let breaking = config.protection.self_destruction_time;
        let mut vars = HashMap::new();
        vars.insert("player".into(), self.owner_name.clone());
        vars.insert(
            "protection_time".into(),
            if protection > -1 {
                config.formatted_time(self.time_left(config, game_time, protection))
            } else {
                config.text.infinity.clone()
            },
        );
        vars.insert(
            "break_time".into(),
            if breaking > -1 {
                config.formatted_time(self.time_left(config, game_time, breaking))
            } else {
                config.text.infinity.clone()
            },
        );
        vars.insert("xp".into(), self.xp.to_string());
        vars.insert("item_count".into(), self.items.len().to_string());
        vars.insert(
            "position".into(),
            format!("{}, {}, {}", self.pos[0], self.pos[1], self.pos[2]),
        );
        vars.insert(
            "world".into(),
            world_name_text(config, &self.world, &self.dimension),
        );
        vars.insert("death_cause".into(), self.death_cause.clone());
        vars.insert("minecraft_day".into(), self.minecraft_day.to_string());
        vars.insert("creation_date".into(), format_date(self.creation_time));
        vars.insert(
            "since_creation".into(),
            config.formatted_time(now_seconds() - self.creation_time),
        );
        vars.insert("id".into(), self.id.to_string());
        vars.insert(
            "cost".into(),
            cost_text(&config.interactions.unlocking_cost).await,
        );
        vars
    }
}

fn format_date(seconds: i64) -> String {
    // dd.MM.yyyy, HH:mm in UTC.
    let days = seconds.div_euclid(86400);
    let secs = seconds.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{day:02}.{month:02}.{year}, {:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60
    )
}

/// Howard Hinnant's days to civil date.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

async fn cost_text(cost: &Cost) -> String {
    match cost.kind.as_str() {
        "free" => text::render("<lang:'text.graves.cost.free'>", &HashMap::new()),
        "creative" => text::render("<lang:'text.graves.cost.creative'>", &HashMap::new()),
        "level" => format!("XP Levels × {}", cost.count),
        _ => {
            let name = match &cost.input {
                Some(value) => item_id(&config_item(value)).await,
                None => "Items".to_string(),
            };
            format!("{name} × {}", cost.count)
        }
    }
}

async fn cost_vars(cost: &Cost) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    vars.insert("cost".into(), cost_text(cost).await);
    vars.insert("count".into(), cost.count.to_string());
    vars
}

fn send(player: &Player, template: &str, vars: &HashMap<String, String>) {
    if template.is_empty() {
        return;
    }
    player.send_system_message(text::component(template, vars), false);
}

fn is_creative(player: &Player) -> bool {
    player.get_gamemode() == GameMode::Creative
}

fn has_node(player: &Player, node: &str, default_op: PermissionLevel) -> bool {
    let full = format!("{PLUGIN_NAME}:{node}");
    match player.has_permission_set(&full) {
        Some(value) => value,
        None => player.get_permission_level() >= default_op,
    }
}

// ---------------------------------------------------------------------------------------------
// Costs
// ---------------------------------------------------------------------------------------------

async fn check_cost(cost: &Cost, player: &Player) -> bool {
    if is_creative(player) {
        return true;
    }
    match cost.kind.as_str() {
        "free" => true,
        "creative" => false,
        "level" => player.get_experience_level() >= cost.count,
        "item" => count_item(cost, player).await >= cost.count,
        _ => false,
    }
}

async fn count_item(cost: &Cost, player: &Player) -> i32 {
    let wanted = cost.input.as_ref().map(config_item);
    let Some(wanted) = wanted else { return 0 };
    let id = item_id(&wanted).await;
    let mut total = 0;
    for slot in 0..MAIN_SLOTS {
        if let Some(stack) = player.get_inventory_item(slot)
            && item_id(&stack).await == id
        {
            total += i32::from(stack.get_count().await);
        }
    }
    total
}

async fn take_cost(cost: &Cost, player: &Player) -> bool {
    if is_creative(player) {
        return true;
    }
    if !check_cost(cost, player).await {
        return false;
    }
    match cost.kind.as_str() {
        "level" => {
            player
                .set_experience_level(player.get_experience_level() - cost.count)
                .await
        }
        "item" => {
            let id = match &cost.input {
                Some(value) => item_id(&config_item(value)).await,
                None => String::new(),
            };
            let mut left = cost.count;
            for slot in 0..MAIN_SLOTS {
                if left <= 0 {
                    break;
                }
                let Some(stack) = player.get_inventory_item(slot) else {
                    continue;
                };
                if item_id(&stack).await != id {
                    continue;
                }
                let have = i32::from(stack.get_count().await);
                if have <= left {
                    left -= have;
                    player.set_inventory_item(slot, None).await;
                } else {
                    stack
                        .set_count(u8::try_from(have - left).unwrap_or(1))
                        .await;
                    player.set_inventory_item(slot, Some(stack)).await;
                    left = 0;
                }
            }
        }
        _ => {}
    }
    true
}

async fn return_cost(cost: &Cost, player: &Player) {
    if is_creative(player) {
        return;
    }
    match cost.kind.as_str() {
        "level" => {
            player
                .set_experience_level(player.get_experience_level() + cost.count)
                .await
        }
        "item" => {
            if let Some(value) = &cost.input {
                let stack = config_item(value);
                stack.set_count(u8::try_from(cost.count).unwrap_or(1)).await;
                give(player, stack).await;
            }
        }
        _ => {}
    }
}

/// Fills matching stacks first, then the first free main slot; hands back what did not fit.
async fn add_stack(player: &Player, stack: ItemStack) -> Option<ItemStack> {
    let wanted = store_item(&stack).await;
    let max = stack.get_max_count().await;
    if max > 1
        && let Some(wanted) = wanted
    {
        for slot in 0..MAIN_SLOTS {
            if stack.get_count().await == 0 {
                break;
            }
            let Some(existing) = player.get_inventory_item(slot) else {
                continue;
            };
            if existing.get_count().await == 0 || existing.get_count().await >= max {
                continue;
            }
            let same = store_item(&existing).await.is_some_and(|other| {
                other.id == wanted.id && other.components == wanted.components
            });
            if !same {
                continue;
            }
            let moved = (max - existing.get_count().await).min(stack.get_count().await);
            existing.set_count(existing.get_count().await + moved).await;
            stack.set_count(stack.get_count().await - moved).await;
            player.set_inventory_item(slot, Some(existing)).await;
        }
        if stack.get_count().await == 0 {
            return None;
        }
    }
    for slot in 0..MAIN_SLOTS {
        if is_empty(&player.get_inventory_item(slot)).await {
            player.set_inventory_item(slot, Some(stack)).await;
            return None;
        }
    }
    Some(stack)
}

/// Puts a stack in the inventory; what does not fit drops at the player's feet.
async fn give(player: &Player, stack: ItemStack) {
    if let Some(rest) = add_stack(player, stack).await {
        let (x, y, z) = player.get_position();
        player.get_world().drop_item((x, y, z), rest).await;
    }
}

// ---------------------------------------------------------------------------------------------
// Worlds and blocks
// ---------------------------------------------------------------------------------------------

fn find_world(server: &Server, name: &str, dimension: &str) -> Option<World> {
    server
        .get_all_worlds()
        .into_iter()
        .find(|world| world.get_name() == name && world.get_dimension() == dimension)
}

/// The block's namespaced id; `get_block` leaves out the `minecraft:` namespace.
fn block_name(world: &World, pos: [i32; 3]) -> String {
    let name = world
        .get_block(BlockPos {
            x: pos[0],
            y: pos[1],
            z: pos[2],
        })
        .name;
    if name.contains(':') {
        name
    } else {
        format!("minecraft:{name}")
    }
}

fn is_air(name: &str) -> bool {
    name.ends_with("air")
}

fn can_replace(world: &World, pos: [i32; 3], any_block: bool) -> bool {
    let block_pos = BlockPos {
        x: pos[0],
        y: pos[1],
        z: pos[2],
    };
    let name = block_name(world, pos);
    if name == GRAVE_BLOCK || world.get_block_entity(block_pos).is_some() {
        return false;
    }
    is_air(&name) || any_block || REPLACEABLE.contains(&name.as_str())
}

fn within_border(world: &World, x: i32, z: i32) -> bool {
    let border = world.get_world_border();
    let half = border.get_diameter() / 2.0;
    let (cx, cz) = (border.get_center_x(), border.get_center_z());
    (f64::from(x) + 0.5 - cx).abs() <= half && (f64::from(z) + 0.5 - cz).abs() <= half
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Check {
    Allow,
    Block,
    BlockClaim,
}

impl Check {
    const fn priority(self) -> i32 {
        match self {
            Self::Allow => 999,
            Self::Block => 0,
            Self::BlockClaim => 1,
        }
    }
}

fn min_max_y(world: &World) -> (i32, i32) {
    let min = world.get_min_y();
    (min, (world.get_max_y() - 1).max(min))
}

/// Where the other graves of this world are, also those whose block is missing.
fn taken_positions(state: &State, world: &World) -> HashSet<[i32; 3]> {
    let (name, dimension) = (world.get_name(), world.get_dimension());
    state
        .saved
        .graves
        .iter()
        .filter(|grave| grave.world == name && grave.dimension == dimension)
        .map(|grave| grave.pos)
        .collect()
}

fn is_valid_pos(
    config: &Config,
    world: &World,
    taken: &HashSet<[i32; 3]>,
    pos: [i32; 3],
    any_block: bool,
) -> Check {
    let (min_y, max_y) = min_max_y(world);
    let inside_border =
        !config.placement.move_inside_world_border || within_border(world, pos[0], pos[2]);
    if taken.contains(&pos)
        || !(can_replace(world, pos, any_block)
            && inside_border
            && pos[1] >= min_y
            && pos[1] <= max_y)
    {
        return Check::Block;
    }
    let dimension = world.get_dimension();
    if let Some(areas) = config.placement.blacklisted_areas.get(&dimension)
        && areas
            .iter()
            .any(|area| area.contains(pos[0], pos[1], pos[2]))
    {
        return Check::BlockClaim;
    }
    Check::Allow
}

fn random_below(limit: u32) -> u32 {
    // No rand in the guest; the clock's nanoseconds are enough to pick a shift direction.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    nanos % limit.max(1)
}

fn find_pos(
    config: &Config,
    world: &World,
    taken: &HashSet<[i32; 3]>,
    origin: [i32; 3],
    max_distance: i32,
    any_block: bool,
    iteration: i32,
) -> (Option<[i32; 3]>, Check) {
    let mut result = is_valid_pos(config, world, taken, origin, any_block);
    if result == Check::Allow {
        return (Some(origin), result);
    }
    let mut line = 1;
    while line <= max_distance {
        let side = line * 2 + 1;
        for oy in 0..side {
            for ox in 0..side {
                for oz in 0..side {
                    if ox > 0 && ox < side - 1 && oy > 0 && oy < side - 1 && oz > 0 && oz < side - 1
                    {
                        continue;
                    }
                    let pos = [
                        origin[0] - line + ox,
                        origin[1] - line + oy,
                        origin[2] - line + oz,
                    ];
                    let temp = is_valid_pos(config, world, taken, pos, any_block);
                    if temp.priority() >= result.priority() {
                        result = temp;
                    }
                    if result == Check::Allow {
                        return (Some(pos), result);
                    }
                }
            }
        }
        line += 1;
    }
    if config.placement.shift_location_on_failure && iteration < config.placement.max_shift_tries {
        let distance = config.placement.max_shift_distance;
        let mut shifted = origin;
        match random_below(6) {
            0 => shifted[0] += distance,
            1 => shifted[0] -= distance,
            2 => shifted[1] += distance,
            3 => shifted[1] -= distance,
            4 => shifted[2] += distance,
            _ => shifted[2] -= distance,
        }
        return find_pos(
            config,
            world,
            taken,
            shifted,
            max_distance,
            any_block,
            iteration + 1,
        );
    }
    (None, result)
}

fn find_grave_position(
    config: &Config,
    world: &World,
    taken: &HashSet<[i32; 3]>,
    block: [i32; 3],
    max_distance: i32,
    any_block: bool,
) -> (Option<[i32; 3]>, Check) {
    let (min_y, max_y) = min_max_y(world);
    let mut pos = block;
    if config.placement.move_inside_world_border {
        let border = world.get_world_border();
        let half = border.get_diameter() / 2.0;
        let min_x = (border.get_center_x() - half).ceil() as i32 + 1;
        let max_x = (border.get_center_x() + half).floor() as i32 - 1;
        let min_z = (border.get_center_z() - half).ceil() as i32 + 1;
        let max_z = (border.get_center_z() + half).floor() as i32 - 1;
        pos = [
            pos[0].clamp(min_x, max_x.max(min_x)),
            pos[1].clamp(min_y, max_y),
            pos[2].clamp(min_z, max_z.max(min_z)),
        ];
    } else {
        pos[1] = pos[1].clamp(min_y, max_y);
    }
    if config.placement.generate_on_ground {
        while is_air(&block_name(world, pos)) && min_y + 2 < pos[1] {
            pos[1] -= 1;
        }
    }
    let first = is_valid_pos(config, world, taken, pos, false);
    if first == Check::Allow {
        return (Some(pos), first);
    }
    let (found, check) = find_pos(config, world, taken, pos, max_distance, false, 0);
    if found.is_none() && any_block {
        return find_pos(config, world, taken, pos, max_distance, true, 0);
    }
    (found, check)
}

// ---------------------------------------------------------------------------------------------
// Visuals: a barrier with display entities on it, like the client sees the mod's grave
// ---------------------------------------------------------------------------------------------

const NOTIFY: pumpkin_plugin_api::wit::pumpkin::plugin::world::BlockFlags =
    pumpkin_plugin_api::wit::pumpkin::plugin::world::BlockFlags::NOTIFY_LISTENERS;

async fn set_block(world: &World, pos: [i32; 3], name: &str) {
    let _ = world
        .set_block_by_name(
            BlockPos {
                x: pos[0],
                y: pos[1],
                z: pos[2],
            },
            name.to_string(),
            NOTIFY,
        )
        .await;
}

async fn hologram_lines(config: &Config, grave: &Grave, game_time: i64) -> Vec<String> {
    let vars = grave.placeholders(config, game_time).await;
    let protected = grave.is_protected(config, game_time);
    let mut lines = vec![
        "<gold><lang:'text.graves.grave_of':'<yellow>${player}'>".to_string(),
        "<yellow>${death_cause}".to_string(),
        "<gray><lang:'text.graves.items_xp':'<white>${item_count}':'<white>${xp}'>".to_string(),
    ];
    if protected && config.protection.non_owner_protection_time > -1 {
        lines.push("<blue><lang:'text.graves.protected_time':'<white>${protection_time}'>".into());
    }
    if config.protection.self_destruction_time > -1 {
        lines.push("<red><lang:'text.graves.break_time':'<white>${break_time}'>".into());
    }
    lines
        .into_iter()
        .map(|line| text::render(&line, &vars))
        .collect()
}

fn find_entity(
    world: &World,
    uuid: &str,
) -> Option<pumpkin_plugin_api::wit::pumpkin::plugin::world::Entity> {
    world.get_entity_by_uuid(parse_uuid(uuid)?)
}

async fn spawn_visuals(config: &Config, world: &World, grave: &mut Grave, game_time: i64) {
    let center = (
        f64::from(grave.pos[0]) + 0.5,
        f64::from(grave.pos[1]) + 0.5,
        f64::from(grave.pos[2]) + 0.5,
    );
    let mut ids = Vec::new();
    let protected = grave.is_protected(config, game_time);
    let skull = world
        .spawn_entity(
            EntityType::ItemDisplay,
            (center.0, center.1 - 0.35, center.2),
        )
        .await;
    if let Some(display) = ItemDisplayEntity::from_entity(&skull) {
        let item = if protected {
            config_item(&config.model.gravestone_item_base)
        } else {
            ItemStack::new("minecraft:skeleton_skull", 1)
        };
        display.set_item(Some(item)).await;
        display.get_display().set_scale(1.0, 1.0, 1.0);
    }
    ids.push(skull.get_uuid().to_string());

    let label = world
        .spawn_entity(
            EntityType::TextDisplay,
            (center.0, center.1 + 0.1, center.2),
        )
        .await;
    if let Some(display) = TextDisplayEntity::from_entity(&label) {
        display.set_text(text::component(
            &hologram_lines(config, grave, game_time).await.join("\n"),
            &HashMap::new(),
        ));
        display.set_line_width(9999);
        display.set_shadow(true);
        let base = display.get_display();
        base.set_scale(0.6, 0.6, 0.6);
        base.set_billboard(BillboardMode::Center);
        base.set_view_range(0.5);
        base.set_brightness(15 << 4 | 15 << 20);
    }
    ids.push(label.get_uuid().to_string());
    grave.entities = ids;
}

/// Removes what is loaded; the rest is remembered and removed once its chunk is back.
fn remove_visuals(shared: &Shared, world: &World, grave: &Grave) {
    let mut missing = Vec::new();
    for uuid in &grave.entities {
        if let Some(entity) = find_entity(world, uuid) {
            entity.remove();
        } else {
            missing.push((grave.world.clone(), grave.dimension.clone(), uuid.clone()));
        }
    }
    if !missing.is_empty() {
        let mut state = shared.state();
        state.saved.stale_visuals.extend(missing);
        state.dirty = true;
    }
}

fn clear_stale_visuals(shared: &Shared, server: &Server) {
    if shared.state().saved.stale_visuals.is_empty() {
        return;
    }
    // One pass over what is loaded: the list can be far longer than the entity list, and this
    // runs inside the server tick.
    for world in server.get_all_worlds() {
        let (name, dimension) = (world.get_name(), world.get_dimension());
        for entity in world.get_entities() {
            let key = (
                name.clone(),
                dimension.clone(),
                entity.get_uuid().to_string(),
            );
            let stale = {
                let mut state = shared.state();
                let stale = state.saved.stale_visuals.remove(&key);
                state.dirty |= stale;
                stale
            };
            if stale {
                entity.remove();
            }
        }
    }
}

/// Whether a player is close enough that the grave's chunk has its entities loaded. Farther away
/// the visuals are only unloaded, and spawning them again would pile up copies in the chunk.
fn has_player_nearby(server: &Server, grave: &Grave) -> bool {
    server.get_all_players().iter().any(|player| {
        let (x, _, z) = player.get_position();
        let world = player.get_world();
        (x - f64::from(grave.pos[0])).abs() <= VISUALS_CHECK_RANGE
            && (z - f64::from(grave.pos[2])).abs() <= VISUALS_CHECK_RANGE
            && world.get_dimension() == grave.dimension
            && world.get_name() == grave.world
    })
}

async fn update_hologram(config: &Config, world: &World, grave: &Grave, game_time: i64) {
    let Some(uuid) = grave.entities.get(1) else {
        return;
    };
    if let Some(entity) = find_entity(world, uuid)
        && let Some(display) = TextDisplayEntity::from_entity(&entity)
    {
        display.set_text(text::component(
            &hologram_lines(config, grave, game_time).await.join("\n"),
            &HashMap::new(),
        ));
    }
}

// ---------------------------------------------------------------------------------------------
// Grave operations
// ---------------------------------------------------------------------------------------------

fn is_loaded(world: &World, pos: [i32; 3]) -> bool {
    world.is_chunk_loaded(pos[0] >> 4, pos[2] >> 4)
}

/// `Grave.destroyGrave`: removes the grave and puts what it held on the ground. Keeps the grave
/// and returns `false` while somebody uses it or its chunk is not there to drop the items in.
async fn destroy_grave(shared: &Shared, server: &Server, id: u64, breaker: Option<&str>) -> bool {
    let config = shared.config();
    let place = shared
        .state()
        .saved
        .graves
        .iter()
        .find(|grave| grave.id == id)
        .map(|grave| (grave.world.clone(), grave.dimension.clone(), grave.pos));
    let Some((world, dimension, pos)) = place else {
        return true;
    };
    let Some(world) = find_world(server, &world, &dimension) else {
        return false;
    };
    if !is_loaded(&world, pos) {
        return false;
    }
    let grave = {
        let mut state = shared.state();
        if state.busy.contains(&id) {
            return false;
        }
        let Some(index) = state.saved.graves.iter().position(|grave| grave.id == id) else {
            return true;
        };
        let grave = state.saved.graves.remove(index);
        state.dirty = true;
        for data in state.saved.players.values_mut() {
            if data.last_grave == Some(id) {
                data.last_grave = None;
                data.has_compass = false;
            }
        }
        grave
    };
    remove_compasses(server, id).await;
    let game_time = shared.state().saved.game_time;
    let natural = grave.should_naturally_break(&config, game_time);
    if breaker != Some(grave.owner.as_str())
        && let Some(owner) =
            parse_uuid(&grave.owner).and_then(|uuid| server.get_player_by_uuid(uuid))
    {
        let template = if natural {
            &config.text.grave_expired
        } else {
            &config.text.grave_broken
        };
        send(
            &owner,
            template,
            &grave.placeholders(&config, game_time).await,
        );
    }
    let center = (
        f64::from(grave.pos[0]) + 0.5,
        f64::from(grave.pos[1]) + 0.5,
        f64::from(grave.pos[2]) + 0.5,
    );
    if config.protection.drop_items_on_expiration || !natural {
        for entry in &grave.items {
            world
                .drop_item(center, restore_item(&entry.item).await)
                .await;
        }
        if grave.xp > 0 {
            world
                .spawn_experience_orb(center, u32::try_from(grave.xp).unwrap_or(0))
                .await;
        }
    }
    remove_visuals(shared, &world, &grave);
    let restore = if breaker.is_some()
        && !config
            .placement
            .restore_replaced_block_after_player_breaking
    {
        "minecraft:air".to_string()
    } else {
        grave.replaced_block.clone()
    };
    if block_name(&world, grave.pos) == GRAVE_BLOCK {
        set_block(&world, grave.pos, &restore).await;
    }
    true
}

/// `Grave.tryBreak`.
async fn try_break(shared: &Shared, server: &Server, id: u64, breaker: Option<&str>) -> bool {
    let config = shared.config();
    let (natural, empty) = {
        let state = shared.state();
        let Some(grave) = state.saved.graves.iter().find(|grave| grave.id == id) else {
            return true;
        };
        let empty = grave.is_empty() && !(config.storage.can_store_only_xp && grave.xp != 0);
        (
            grave.should_naturally_break(&config, state.saved.game_time),
            empty,
        )
    };
    if natural || empty {
        destroy_grave(shared, server, id, breaker).await;
        return true;
    }
    false
}

/// `Grave.quickEquip`.
async fn quick_equip(shared: &Shared, server: &Server, player: &Player, id: u64) {
    let config = shared.config();
    let name = player.get_id().to_string();
    let Some(busy) = shared.lock_grave(id) else {
        return;
    };
    let (items, xp, paid) = {
        let state = shared.state();
        let game_time = state.saved.game_time;
        let Some(grave) = state.saved.graves.iter().find(|grave| grave.id == id) else {
            return;
        };
        let admin =
            is_creative(player) && has_node(player, "can_open_others", PermissionLevel::Three);
        if !(grave.has_access(&config, game_time, &name) || admin) {
            return;
        }
        (grave.items.clone(), grave.xp, grave.require_payment)
    };
    if paid && !pay_for_unlock(shared, player, id).await {
        return;
    }
    let inventory = player.get_inventory();
    let mut left = Vec::new();
    for entry in items {
        let stack = restore_item(&entry.item).await;

        let placed = match entry.slot {
            slot if (0..i32::from(MAIN_SLOTS)).contains(&slot) => {
                let slot = u8::try_from(slot).unwrap_or(0);
                if is_empty(&player.get_inventory_item(slot)).await {
                    player
                        .set_inventory_item(slot, Some(restore_item(&entry.item).await))
                        .await;
                    true
                } else {
                    false
                }
            }
            SLOT_BOOTS if is_empty(&inventory.get_boots()).await => {
                inventory
                    .set_boots(Some(restore_item(&entry.item).await))
                    .await;
                true
            }
            SLOT_LEGGINGS if is_empty(&inventory.get_leggings()).await => {
                inventory
                    .set_leggings(Some(restore_item(&entry.item).await))
                    .await;
                true
            }
            SLOT_CHESTPLATE if is_empty(&inventory.get_chestplate()).await => {
                inventory
                    .set_chestplate(Some(restore_item(&entry.item).await))
                    .await;
                true
            }
            SLOT_HELMET if is_empty(&inventory.get_helmet()).await => {
                inventory
                    .set_helmet(Some(restore_item(&entry.item).await))
                    .await;
                true
            }
            SLOT_OFFHAND if is_empty(&inventory.get_off_hand()).await => {
                inventory
                    .set_off_hand(Some(restore_item(&entry.item).await))
                    .await;
                true
            }
            _ => false,
        };
        if !placed {
            left.push((entry, stack));
        }
    }
    let mut remaining = Vec::new();
    for (mut entry, stack) in left {
        // The grave keeps what the inventory cannot take.
        if let Some(rest) = add_stack(player, stack).await {
            entry.item.count = rest.get_count().await;
            remaining.push(entry);
        }
    }
    player.add_experience_points(xp).await;
    {
        let mut state = shared.state();
        if let Some(grave) = state.saved.graves.iter_mut().find(|grave| grave.id == id) {
            grave.items = remaining;
            grave.xp = 0;
        }
        state.dirty = true;
    }
    drop(busy);
    try_break(shared, server, id, Some(&name)).await;
}

async fn pay_for_unlock(shared: &Shared, player: &Player, id: u64) -> bool {
    let config = shared.config();
    let name = player.get_id().to_string();
    {
        let state = shared.state();
        let game_time = state.saved.game_time;
        let Some(grave) = state.saved.graves.iter().find(|grave| grave.id == id) else {
            return false;
        };
        if !grave.has_access(&config, game_time, &name) {
            send(
                player,
                &config.text.grave_access_payment_no_access,
                &HashMap::new(),
            );
            return false;
        }
    }
    let cost = &config.interactions.unlocking_cost;
    if take_cost(cost, player).await {
        let mut state = shared.state();
        if let Some(grave) = state.saved.graves.iter_mut().find(|grave| grave.id == id) {
            grave.require_payment = false;
        }
        state.dirty = true;
        drop(state);
        send(
            player,
            &config.text.grave_payment_accepted,
            &cost_vars(cost).await,
        );
        true
    } else {
        send(
            player,
            &config.text.grave_payment_failed,
            &cost_vars(cost).await,
        );
        false
    }
}

/// `Grave.moveTo`, for the fetch button.
async fn move_grave(
    shared: &Shared,
    server: &Server,
    id: u64,
    to_world: &World,
    to: [i32; 3],
) -> bool {
    let config = shared.config();
    let (min_y, max_y) = min_max_y(to_world);
    if !(can_replace(to_world, to, config.placement.replace_any_block)
        && within_border(to_world, to[0], to[2])
        && to[1] >= min_y
        && to[1] <= max_y)
    {
        return false;
    }
    let Some(_busy) = shared.lock_grave(id) else {
        return false;
    };
    let game_time = shared.state().saved.game_time;
    let old = {
        let state = shared.state();
        let Some(grave) = state.saved.graves.iter().find(|grave| grave.id == id) else {
            return false;
        };
        grave.clone()
    };
    if let Some(world) = find_world(server, &old.world, &old.dimension) {
        remove_visuals(shared, &world, &old);
        if block_name(&world, old.pos) == GRAVE_BLOCK {
            set_block(&world, old.pos, &old.replaced_block).await;
        }
    }
    let replaced = block_name(to_world, to);
    let mut moved = old;
    moved.world = to_world.get_name();
    moved.dimension = to_world.get_dimension();
    moved.pos = to;
    moved.replaced_block = if is_air(&replaced) {
        "minecraft:air".into()
    } else {
        replaced
    };
    set_block(to_world, to, GRAVE_BLOCK).await;
    spawn_visuals(&config, to_world, &mut moved, game_time).await;
    let mut state = shared.state();
    if let Some(grave) = state.saved.graves.iter_mut().find(|grave| grave.id == id) {
        *grave = moved;
    }
    state.dirty = true;
    true
}

// ---------------------------------------------------------------------------------------------
// Death
// ---------------------------------------------------------------------------------------------

fn xp_points(config: &Config, player: &Player) -> i32 {
    let level = player.get_experience_level();
    let progress = f64::from(player.get_experience_progress());
    let needed = |level: i32| -> f64 {
        if level >= 30 {
            f64::from(112 + (level - 30) * 9)
        } else if level >= 15 {
            f64::from(37 + (level - 15) * 5)
        } else {
            f64::from(7 + level * 2)
        }
    };
    let percent = config.storage.experience_percent_setting_value / 100.0;
    match config.storage.experience_type.as_str() {
        "vanilla" | "drop" => (level * 7).min(100),
        "percent_points" => {
            let mut points = 0.0;
            for i in 0..level {
                points += needed(i);
            }
            points += progress * needed(level);
            (points * percent) as i32
        }
        "percent_levels" => {
            let mut points = 0.0;
            let mut i = 0;
            while f64::from(i) < f64::from(level) * percent {
                points += needed(i);
                i += 1;
            }
            points += progress * needed(level) * percent;
            points as i32
        }
        _ => 0,
    }
}

/// What the grave stores, and the stacks it cannot store with their slots.
async fn collect_items(player: &Player) -> (Vec<GraveItem>, Vec<(u8, ItemStack)>) {
    let mut items = Vec::new();
    let mut unstorable = Vec::new();
    for slot in 0..INVENTORY_SLOTS {
        let stack = player.get_inventory_item(slot);
        if is_empty(&stack).await {
            continue;
        }
        let Some(stack) = stack else { continue };
        match store_item(&stack).await {
            Some(item) => items.push(GraveItem {
                item,
                slot: i32::from(slot),
            }),
            None => unstorable.push((slot, stack)),
        }
    }
    (items, unstorable)
}

/// `GraveUtils.createGrave`. `Ok(false)` when there is nothing to store. Without a grave the
/// inventory is left alone, so the server drops it.
async fn create_grave(
    shared: &Arc<Shared>,
    server: &Server,
    player: &Player,
    cause: &str,
) -> Result<bool, String> {
    let config = shared.config();
    let world = player.get_world();
    let world_name = world.get_name();
    let dimension = world.get_dimension();
    let (px, py, pz) = player.get_position();
    let block = [px.floor() as i32, py.floor() as i32, pz.floor() as i32];
    let vars = {
        let mut vars = HashMap::new();
        vars.insert(
            "position".to_string(),
            format!("{}, {}, {}", block[0], block[1], block[2]),
        );
        vars.insert(
            "world".to_string(),
            world_name_text(&config, &world_name, &dimension),
        );
        vars
    };
    let (items, unstorable) = collect_items(player).await;
    let xp = if config.storage.experience_type == "drop" {
        0
    } else {
        xp_points(&config, player)
    };
    if items.is_empty() && (!config.storage.can_store_only_xp || xp == 0) {
        return Ok(false);
    }
    if config.placement.blacklisted_worlds.contains(&dimension)
        || config
            .placement
            .blacklisted_worlds
            .contains(&format!("minecraft:{world_name}"))
        || config.placement.player_grave_limit == 0
    {
        return Err("graves are turned off here in config.json".to_string());
    }
    let taken = taken_positions(&shared.state(), &world);
    let (pos, check) = find_grave_position(
        &config,
        &world,
        &taken,
        block,
        config.placement.max_distance_from_source_location,
        config.placement.replace_any_block,
    );
    let Some(pos) = pos else {
        let template = match check {
            Check::BlockClaim => &config.placement.creation_claim_failure_text,
            _ => &config.placement.creation_default_failure_text,
        };
        send(player, template, &vars);
        return Err("no free position near the player".to_string());
    };
    let owner = player.get_id().to_string();
    let replaced = block_name(&world, pos);
    let (id, game_time) = {
        let mut state = shared.state();
        let id = state.saved.next_id;
        state.saved.next_id += 1;
        (id, state.saved.game_time)
    };
    let created = {
        let mut grave = Grave {
            id,
            owner: owner.clone(),
            owner_name: player.get_name(),
            xp,
            creation_time: now_seconds(),
            game_creation_time: game_time,
            death_cause: cause.to_string(),
            minecraft_day: i64::try_from(world.get_time_of_day() / 24000).unwrap_or(0),
            world: world_name,
            dimension,
            pos,
            allowed: Vec::new(),
            items,
            protection_enabled: true,
            require_payment: !config.interactions.unlocking_cost.is_free(),
            replaced_block: if is_air(&replaced) || replaced == GRAVE_BLOCK {
                "minecraft:air".into()
            } else {
                replaced
            },
            model: pick_model(&config, player),
            entities: Vec::new(),
        };
        let mut state = shared.state();
        state.saved.graves.push(grave.clone());
        drop(state);
        set_block(&world, pos, GRAVE_BLOCK).await;
        if block_name(&world, pos) != GRAVE_BLOCK {
            shared.state().saved.graves.retain(|grave| grave.id != id);
            return Err(format!("the grave block could not be placed at {pos:?}"));
        }
        let mut state = shared.state();
        state.saved.players.entry(owner).or_default().last_grave = Some(id);
        drop(state);
        // On disk before the inventory is emptied: a crash can then never lose the items.
        shared.save();
        player.get_inventory().clear_all().await;
        for (slot, stack) in unstorable {
            // Put back so the server drops it.
            warn!(player = %grave.owner_name, slot, "A grave cannot store this item, it drops instead");
            player.set_inventory_item(slot, Some(stack)).await;
        }
        if config.storage.experience_type != "drop" {
            player.set_experience_level(0).await;
            player.set_experience_progress(0.0).await;
            player.set_experience_points(0).await;
        }
        spawn_visuals(&config, &world, &mut grave, game_time).await;
        let mut state = shared.state();
        if let Some(saved) = state.saved.graves.iter_mut().find(|saved| saved.id == id) {
            saved.entities.clone_from(&grave.entities);
        }
        state.dirty = true;
        drop(state);
        grave
    };
    let game_time = shared.state().saved.game_time;
    send(
        player,
        &config.text.grave_created,
        &created.placeholders(&config, game_time).await,
    );
    if config.placement.player_grave_limit > -1 {
        let mut mine: Vec<(i64, u64)> = shared
            .state()
            .saved
            .graves
            .iter()
            .filter(|grave| grave.owner == created.owner)
            .map(|grave| (grave.creation_time, grave.id))
            .collect();
        mine.sort_unstable();
        let limit = usize::try_from(config.placement.player_grave_limit).unwrap_or(0);
        while mine.len() > limit {
            let (_, oldest) = mine.remove(0);
            destroy_grave(shared, server, oldest, None).await;
        }
    }
    Ok(true)
}

fn pick_model(config: &Config, _player: &Player) -> String {
    config.model.default.clone()
}

// ---------------------------------------------------------------------------------------------
// Compass
// ---------------------------------------------------------------------------------------------

fn compass_nbt(id: u64) -> NbtTree {
    NbtTree {
        root: 0,
        tags: vec![NbtTag::Long(i64::try_from(id).unwrap_or(0))],
    }
}

async fn create_compass(grave: &Grave, to_vanilla: bool) -> ItemStack {
    let stack = ItemStack::new(COMPASS_ID, 1);
    stack
        .set_custom_data(
            PLUGIN_NAME.to_string(),
            "grave_id".to_string(),
            compass_nbt(grave.id),
        )
        .await;
    stack
        .set_custom_data(
            PLUGIN_NAME.to_string(),
            "to_vanilla".to_string(),
            NbtTree {
                root: 0,
                tags: vec![NbtTag::Byte(i8::from(to_vanilla))],
            },
        )
        .await;
    stack
        .set_custom_name(Some(TextComponent::translate(
            "item.universal_graves.grave_compass",
            vec![],
        )))
        .await;
    stack
        .set_custom_name(Some(text::component(
            "<white><lang:'item.universal_graves.grave_compass'>",
            &HashMap::new(),
        )))
        .await;
    stack
        .set_component(DataComponent::LodestoneTracker, lodestone_bytes(grave))
        .await;
    stack
}

fn varint(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Network encoding of `LodestoneTracker`: optional global position, tracked flag.
fn lodestone_bytes(grave: &Grave) -> Vec<u8> {
    let dimension = grave.dimension.as_bytes();
    let mut out = vec![1u8];
    varint(u32::try_from(dimension.len()).unwrap_or(0), &mut out);
    out.extend_from_slice(dimension);
    let x = i64::from(grave.pos[0]) & 0x03FF_FFFF;
    let y = i64::from(grave.pos[1]) & 0x0FFF;
    let z = i64::from(grave.pos[2]) & 0x03FF_FFFF;
    out.extend_from_slice(&((x << 38) | (z << 12) | y).to_be_bytes());
    out.push(1);
    out
}

async fn compass_grave_id(stack: &ItemStack) -> Option<u64> {
    if item_id(stack).await != COMPASS_ID {
        return None;
    }
    let tree = stack
        .get_custom_data(PLUGIN_NAME.to_string(), "grave_id".to_string())
        .await?;
    match tree.tags.get(usize::try_from(tree.root).ok()?)? {
        NbtTag::Long(id) => u64::try_from(*id).ok(),
        _ => None,
    }
}

/// The compasses that point at a grave that is gone.
async fn remove_compasses(server: &Server, id: u64) {
    for player in server.get_all_players() {
        for slot in 0..INVENTORY_SLOTS {
            if let Some(stack) = player.get_inventory_item(slot)
                && compass_grave_id(&stack).await == Some(id)
            {
                player.set_inventory_item(slot, None).await;
            }
        }
    }
}

/// Takes the compasses of graves that no longer exist out of a player's inventory, for graves
/// that were removed while the owner was offline.
async fn remove_stale_compasses(shared: &Shared, player: &Player) {
    for slot in 0..INVENTORY_SLOTS {
        let Some(stack) = player.get_inventory_item(slot) else {
            continue;
        };
        let Some(id) = compass_grave_id(&stack).await else {
            continue;
        };
        if !shared
            .state()
            .saved
            .graves
            .iter()
            .any(|grave| grave.id == id)
        {
            player.set_inventory_item(slot, None).await;
        }
    }
}

/// Takes every grave compass from a player who died and remembers them for the respawn. Left in
/// the inventory they would end up in a new grave that holds nothing else.
async fn take_compasses(shared: &Shared, player: &Player) {
    let mut ids = Vec::new();
    for slot in 0..INVENTORY_SLOTS {
        if let Some(stack) = player.get_inventory_item(slot)
            && let Some(id) = compass_grave_id(&stack).await
        {
            player.set_inventory_item(slot, None).await;
            ids.push(id);
        }
    }
    if !ids.is_empty() {
        shared
            .state()
            .carried_compasses
            .entry(player.get_id().to_string())
            .or_default()
            .extend(ids);
    }
}

async fn give_compass_if_needed(shared: &Shared, player: &Player) {
    remove_stale_compasses(shared, player).await;
    let config = shared.config();
    if !config.interactions.give_death_compass {
        return;
    }
    let owner = player.get_id().to_string();
    let graves: Vec<Grave> = {
        let mut state = shared.state();
        let mut ids = state.carried_compasses.remove(&owner).unwrap_or_default();
        if let Some(data) = state.saved.players.get_mut(&owner)
            && !data.has_compass
            && let Some(id) = data.last_grave
        {
            data.has_compass = true;
            ids.push(id);
            state.dirty = true;
        }
        state
            .saved
            .graves
            .iter()
            .filter(|grave| ids.contains(&grave.id))
            .cloned()
            .collect()
    };
    for grave in graves {
        give(player, create_compass(&grave, false).await).await;
    }
}

/// Gives the compasses a moment after a join or respawn, once the player is alive.
fn schedule_compass(shared: Arc<Shared>, uuid: String, delay: u64, attempts: u32) {
    schedule_delayed_task(delay, move |server| async move {
        let Some(player) = parse_uuid(&uuid).and_then(|id| server.get_player_by_uuid(id)) else {
            return;
        };
        if player.get_health() > 0.0 {
            give_compass_if_needed(&shared, &player).await;
        } else if attempts > 1 {
            schedule_compass(shared, uuid, delay, attempts - 1);
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Menus
// ---------------------------------------------------------------------------------------------

async fn icon_stack(icon: &Icon, vars: &HashMap<String, String>) -> ItemStack {
    let stack = config_item(&icon.icon);
    let lines = icon.lines();
    if let Some(name) = lines.first() {
        stack
            .set_custom_name(Some(text::component(name, vars)))
            .await;
    }
    let lore: Vec<TextComponent> = lines
        .iter()
        .skip(1)
        .map(|line| text::component(line, vars))
        .collect();
    stack.set_lore(lore).await;
    stack
}

async fn filler(config: &Config) -> ItemStack {
    icon_stack(&config.ui.bar, &HashMap::new()).await
}

async fn open_list(
    shared: &Arc<Shared>,
    server: &Server,
    player: &Player,
    kind: UiKind,
    page: usize,
) {
    let config = shared.config();
    let UiKind::List {
        target,
        target_name,
        modify,
        fetch,
        all,
    } = &kind
    else {
        return;
    };
    let (modify, fetch, all) = (*modify, *fetch, *all);
    let (graves, game_time) = {
        let state = shared.state();
        let mut graves: Vec<Grave> = state
            .saved
            .graves
            .iter()
            .filter(|grave| all || grave.owner == *target)
            .cloned()
            .collect();
        graves.sort_by_key(|grave| grave.id);
        (graves, state.saved.game_time)
    };
    let pages = graves.len() / PAGE_SIZE + 1;
    let page = page.min(pages - 1);
    let mut vars = HashMap::new();
    vars.insert("player".to_string(), target_name.clone());
    let title = if all {
        &config.ui.admin_title
    } else {
        &config.ui.title
    };
    let gui = Gui::new(Screen::Generic9x5, text::component(title, &vars));
    gui.set_allow_grab_items(false).await;
    gui.set_allow_put_items(false).await;
    for slot in 0..45u32 {
        gui.set_item(slot, filler(&config).await).await;
    }
    for slot in 0..PAGE_SIZE {
        gui.set_item(
            u32::try_from(slot).unwrap_or(0),
            ItemStack::new("minecraft:air", 1),
        )
        .await;
        if let Some(grave) = graves.get(page * PAGE_SIZE + slot) {
            let protected = grave.is_protected(&config, game_time);
            let icon = if all {
                config.ui.admin_list_grave_icon.get(protected)
            } else {
                config.ui.list_grave_icon.get(protected)
            };
            gui.set_item(
                u32::try_from(slot).unwrap_or(0),
                icon_stack(icon, &grave.placeholders(&config, game_time).await).await,
            )
            .await;
        }
    }
    if page > 0 {
        gui.set_item(
            38,
            icon_stack(&config.ui.previous_button.base, &HashMap::new()).await,
        )
        .await;
    }
    if page + 1 < pages {
        gui.set_item(
            42,
            icon_stack(&config.ui.next_button.base, &HashMap::new()).await,
        )
        .await;
    }
    player.open_gui(gui).await;
    let _ = (modify, fetch, server);
    let opened = shared.state().tick;
    shared
        .state()
        .uis
        .insert(player.get_id().to_string(), OpenUi { kind, page, opened });
}

async fn open_grave(shared: &Arc<Shared>, player: &Player, kind: UiKind, page: usize) {
    let config = shared.config();
    let UiKind::Grave {
        id,
        modify,
        fetch,
        confirm_protect,
        confirm_fetch,
        ..
    } = &kind
    else {
        return;
    };
    let (id, modify, fetch, confirm_protect, confirm_fetch) =
        (*id, *modify, *fetch, *confirm_protect, *confirm_fetch);
    let name = player.get_id().to_string();
    let (grave, game_time) = {
        let state = shared.state();
        let Some(grave) = state.saved.graves.iter().find(|grave| grave.id == id) else {
            return;
        };
        (grave.clone(), state.saved.game_time)
    };
    let admin = is_creative(player) && has_node(player, "can_open_others", PermissionLevel::Three);
    let has_access = grave.has_access(&config, game_time, &name) || admin;
    let can_take = (!grave.require_payment && has_access) || admin;
    let vars = grave.placeholders(&config, game_time).await;
    let protected = grave.is_protected(&config, game_time);
    let pages = grave.items.len() / PAGE_SIZE + 1;
    let page = page.min(pages - 1);
    let gui = Gui::new(Screen::Generic9x5, text::component(&config.ui.title, &vars));
    gui.set_allow_grab_items(false).await;
    gui.set_allow_put_items(false).await;
    for slot in 0..45u32 {
        gui.set_item(slot, filler(&config).await).await;
    }
    for slot in 0..PAGE_SIZE {
        gui.set_item(
            u32::try_from(slot).unwrap_or(0),
            ItemStack::new("minecraft:air", 1),
        )
        .await;
        if let Some(entry) = grave.items.get(page * PAGE_SIZE + slot) {
            gui.set_item(
                u32::try_from(slot).unwrap_or(0),
                restore_item(&entry.item).await,
            )
            .await;
        }
    }
    let has_back = matches!(&kind, UiKind::Grave { back: Some(_), .. });
    gui.set_item(
        36,
        icon_stack(config.ui.grave_info.get(protected), &vars).await,
    )
    .await;
    if grave.require_payment
        && (config.interactions.allow_remote_unlocking
            || has_node(player, "can_unlock_remotely", PermissionLevel::Three))
    {
        let affordable = check_cost(&config.interactions.unlocking_cost, player).await;
        let mut cost = vars.clone();
        cost.extend(cost_vars(&config.interactions.unlocking_cost).await);
        gui.set_item(
            37,
            icon_stack(config.ui.unlock_grave.get(affordable), &cost).await,
        )
        .await;
    }
    // Slot 38: remove protection (or break), as `getRemoveProtection`.
    if protected
        && has_access
        && (config.interactions.allow_remote_protection_removal
            || has_node(
                player,
                "can_remove_protection_remotely",
                PermissionLevel::Three,
            ))
    {
        gui.set_item(
            38,
            icon_stack(
                config.ui.remove_protection_button.get(!confirm_protect),
                &vars,
            )
            .await,
        )
        .await;
    } else if modify
        || (can_take
            && (config.interactions.allow_remote_breaking
                || has_node(player, "can_break_remotely", PermissionLevel::Three)))
    {
        gui.set_item(
            38,
            icon_stack(config.ui.break_grave_button.get(!confirm_protect), &vars).await,
        )
        .await;
    }
    let can_teleport = config.teleportation.cost.kind != "creative" || is_creative(player);
    if can_take && modify {
        gui.set_item(39, icon_stack(&config.ui.quick_pickup_button, &vars).await)
            .await;
    } else if can_teleport {
        let affordable = check_cost(&config.teleportation.cost, player).await;
        let mut cost = vars.clone();
        cost.extend(cost_vars(&config.teleportation.cost).await);
        gui.set_item(
            39,
            icon_stack(config.ui.teleport_button.get(affordable), &cost).await,
        )
        .await;
    }
    if fetch {
        gui.set_item(
            40,
            icon_stack(config.ui.fetch_button.get(!confirm_fetch), &vars).await,
        )
        .await;
    }
    if page > 0 {
        gui.set_item(
            41,
            icon_stack(&config.ui.previous_button.base, &HashMap::new()).await,
        )
        .await;
    }
    if page + 1 < pages {
        gui.set_item(
            42 + u32::from(has_back),
            icon_stack(&config.ui.next_button.base, &HashMap::new()).await,
        )
        .await;
    }
    if has_back {
        gui.set_item(
            44,
            icon_stack(&config.ui.back_button, &HashMap::new()).await,
        )
        .await;
    }
    player.open_gui(gui).await;
    let opened = shared.state().tick;
    shared
        .state()
        .uis
        .insert(name, OpenUi { kind, page, opened });
}

async fn reopen(shared: &Arc<Shared>, server: &Server, uuid: &str, kind: UiKind, page: usize) {
    let Some(player) = parse_uuid(uuid).and_then(|id| server.get_player_by_uuid(id)) else {
        return;
    };
    match kind {
        UiKind::List { .. } => open_list(shared, server, &player, kind, page).await,
        UiKind::Grave { .. } => open_grave(shared, &player, kind, page).await,
    }
}

fn clone_kind(kind: &UiKind) -> UiKind {
    match kind {
        UiKind::List {
            target,
            target_name,
            modify,
            fetch,
            all,
        } => UiKind::List {
            target: target.clone(),
            target_name: target_name.clone(),
            modify: *modify,
            fetch: *fetch,
            all: *all,
        },
        UiKind::Grave {
            id,
            modify,
            fetch,
            back,
            confirm_protect,
            confirm_fetch,
        } => UiKind::Grave {
            id: *id,
            modify: *modify,
            fetch: *fetch,
            back: back.as_ref().map(|inner| Box::new(clone_kind(inner))),
            confirm_protect: *confirm_protect,
            confirm_fetch: *confirm_fetch,
        },
    }
}

struct ClickHandler(Arc<Shared>);

impl EventHandler<InventoryClickEvent> for ClickHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, InventoryClickEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let uuid = event.player.get_id().to_string();
        let (kind, page) = {
            let state = self.0.state();
            let Some(open) = state.uis.get(&uuid) else {
                return;
            };
            (clone_kind(&open.kind), open.page)
        };
        event.cancelled = true;
        let Ok(slot) = usize::try_from(event.raw_slot) else {
            {
                let _ = event_ref.set(event);
                return;
            }
        };
        if slot >= 45 {
            {
                let _ = event_ref.set(event);
                return;
            }
        }
        let shared = Arc::clone(&self.0);
        let config = shared.config();
        let player_name = uuid.clone();
        schedule_delayed_task(1, move |server| async move {
            let Some(player) =
                parse_uuid(&player_name).and_then(|id| server.get_player_by_uuid(id))
            else {
                return;
            };
            handle_click(
                &shared,
                &config,
                &server,
                &player,
                clone_kind(&kind),
                page,
                slot,
            )
            .await;
        });
        let _ = server;
        let _ = event_ref.set(event);
    }
}

async fn handle_click(
    shared: &Arc<Shared>,
    config: &Config,
    server: &Server,
    player: &Player,
    kind: UiKind,
    page: usize,
    slot: usize,
) {
    let uuid = player.get_id().to_string();
    match kind {
        UiKind::List {
            ref target,
            modify,
            fetch,
            all,
            ..
        } => {
            let _ = target;
            if slot < PAGE_SIZE {
                let graves: Vec<u64> = {
                    let state = shared.state();
                    let mut list: Vec<&Grave> = state
                        .saved
                        .graves
                        .iter()
                        .filter(|grave| {
                            all || matches!(&kind, UiKind::List { target, .. } if grave.owner == *target)
                        })
                        .collect();
                    list.sort_by_key(|grave| grave.id);
                    list.iter().map(|grave| grave.id).collect()
                };
                if let Some(id) = graves.get(page * PAGE_SIZE + slot) {
                    open_grave(
                        shared,
                        player,
                        UiKind::Grave {
                            id: *id,
                            modify,
                            fetch,
                            back: Some(Box::new(clone_kind(&kind))),
                            confirm_protect: false,
                            confirm_fetch: false,
                        },
                        0,
                    )
                    .await;
                }
            } else if slot == 38 {
                reopen(
                    shared,
                    server,
                    &uuid,
                    clone_kind(&kind),
                    page.saturating_sub(1),
                )
                .await;
            } else if slot == 42 {
                reopen(shared, server, &uuid, clone_kind(&kind), page + 1).await;
            }
        }
        UiKind::Grave {
            id,
            modify,
            fetch,
            ref back,
            confirm_protect,
            confirm_fetch,
        } => {
            grave_click(
                shared,
                config,
                server,
                player,
                GraveClick {
                    id,
                    modify,
                    fetch,
                    back,
                    confirm_protect,
                    confirm_fetch,
                    page,
                    slot,
                },
            )
            .await
        }
    }
}

struct GraveClick<'a> {
    id: u64,
    modify: bool,
    fetch: bool,
    back: &'a Option<Box<UiKind>>,
    confirm_protect: bool,
    confirm_fetch: bool,
    page: usize,
    slot: usize,
}

fn rebuild(c: &GraveClick<'_>, protect: bool, fetch_confirm: bool) -> UiKind {
    UiKind::Grave {
        id: c.id,
        modify: c.modify,
        fetch: c.fetch,
        back: c.back.as_ref().map(|inner| Box::new(clone_kind(inner))),
        confirm_protect: protect,
        confirm_fetch: fetch_confirm,
    }
}

async fn grave_click(
    shared: &Arc<Shared>,
    config: &Config,
    server: &Server,
    player: &Player,
    c: GraveClick<'_>,
) {
    let name = player.get_id().to_string();
    let (grave, game_time) = {
        let found = {
            let state = shared.state();
            let grave = state.saved.graves.iter().find(|grave| grave.id == c.id);
            grave.map(|grave| (grave.clone(), state.saved.game_time))
        };
        let Some(found) = found else {
            player.close_inventory().await;
            return;
        };
        found
    };
    let admin = is_creative(player) && has_node(player, "can_open_others", PermissionLevel::Three);
    let can_take = (!grave.require_payment && grave.has_access(config, game_time, &name)) || admin;
    let has_back = c.back.is_some();
    if c.slot < PAGE_SIZE {
        if !(c.modify && can_take) {
            return;
        }
        let index = c.page * PAGE_SIZE + c.slot;
        let entry = {
            let mut state = shared.state();
            if state.busy.contains(&c.id) {
                return;
            }
            let Some(grave) = state.saved.graves.iter_mut().find(|grave| grave.id == c.id) else {
                return;
            };
            if index >= grave.items.len() {
                return;
            }
            state.dirty = true;
            let id = c.id;
            state
                .saved
                .graves
                .iter_mut()
                .find(|grave| grave.id == id)
                .map(|grave| grave.items.remove(index))
        };
        if let Some(entry) = entry {
            give(player, restore_item(&entry.item).await).await;
        }
        if try_break(shared, server, c.id, Some(&name)).await {
            player.close_inventory().await;
        } else {
            reopen(shared, server, &name, rebuild(&c, false, false), c.page).await;
        }
        return;
    }
    match c.slot {
        37 if grave.require_payment => {
            let Some(busy) = shared.lock_grave(c.id) else {
                return;
            };
            pay_for_unlock(shared, player, c.id).await;
            drop(busy);
            reopen(shared, server, &name, rebuild(&c, false, false), c.page).await;
        }
        38 => {
            let protected = grave.is_protected(config, game_time);
            if protected {
                if c.confirm_protect {
                    let mut state = shared.state();
                    if let Some(grave) =
                        state.saved.graves.iter_mut().find(|grave| grave.id == c.id)
                    {
                        grave.protection_enabled = false;
                    }
                    state.dirty = true;
                    drop(state);
                    reopen(shared, server, &name, rebuild(&c, false, false), c.page).await;
                } else {
                    reopen(shared, server, &name, rebuild(&c, true, false), c.page).await;
                }
            } else if c.confirm_protect {
                if !destroy_grave(shared, server, c.id, Some(&name)).await {
                    player.send_system_message(
                        TextComponent::text("This grave is too far away to break right now."),
                        false,
                    );
                }
                player.close_inventory().await;
            } else {
                reopen(shared, server, &name, rebuild(&c, true, false), c.page).await;
            }
        }
        39 => {
            if can_take && c.modify {
                quick_equip(shared, server, player, c.id).await;
                if shared.state().saved.graves.iter().any(|g| g.id == c.id) {
                    reopen(shared, server, &name, rebuild(&c, false, false), c.page).await;
                } else {
                    player.close_inventory().await;
                }
            } else if config.teleportation.cost.kind != "creative" || is_creative(player) {
                if take_cost(&config.teleportation.cost, player).await {
                    player.close_inventory().await;
                    start_teleport(shared, config, player, &grave);
                }
            }
        }
        40 if c.fetch => {
            if c.confirm_fetch {
                let world = player.get_world();
                let (x, y, z) = player.get_position();
                let ok = move_grave(
                    shared,
                    server,
                    c.id,
                    &world,
                    [x.floor() as i32, y.floor() as i32, z.floor() as i32],
                )
                .await;
                if ok {
                    player.close_inventory().await;
                } else {
                    reopen(shared, server, &name, rebuild(&c, false, false), c.page).await;
                    player.send_system_message(
                        text::component(
                            "<red><lang:'text.graves.gui.fetch_failed'>",
                            &HashMap::new(),
                        ),
                        false,
                    );
                }
            } else {
                reopen(shared, server, &name, rebuild(&c, false, true), c.page).await;
            }
        }
        41 => {
            reopen(
                shared,
                server,
                &name,
                rebuild(&c, false, false),
                c.page.saturating_sub(1),
            )
            .await
        }
        42 | 43 if (c.slot == 42 && !has_back) || (c.slot == 43 && has_back) => {
            reopen(shared, server, &name, rebuild(&c, false, false), c.page + 1).await;
        }
        44 if has_back => {
            if let Some(inner) = c.back {
                reopen(shared, server, &name, clone_kind(inner), 0).await;
            }
        }
        _ => {}
    }
}

struct CloseHandler(Arc<Shared>);

impl EventHandler<InventoryCloseEvent> for CloseHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryCloseEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        // Opening a new menu closes the old one first; the entry is rewritten right after.
        let uuid = event.player.get_id().to_string();
        let shared = Arc::clone(&self.0);
        let closed_at = shared.state().tick;
        schedule_delayed_task(2, move |_server| async move {
            let mut state = shared.state();
            if state
                .uis
                .get(&uuid)
                .is_some_and(|open| open.opened < closed_at)
            {
                state.uis.remove(&uuid);
            }
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Teleport
// ---------------------------------------------------------------------------------------------

/// `GraveUtils.teleportToGrave`.
fn start_teleport(shared: &Arc<Shared>, config: &Config, player: &Player, grave: &Grave) {
    let creative = is_creative(player);
    let template = if config.teleportation.allow_movement_while_waiting || creative {
        &config.teleportation.text.timer_allow_moving
    } else {
        &config.teleportation.text.timer
    };
    let mut vars = HashMap::new();
    vars.insert(
        "time".to_string(),
        if creative {
            "0".to_string()
        } else {
            config.teleportation.required_time.to_string()
        },
    );
    send(player, template, &vars);
    let target = (
        f64::from(grave.pos[0]),
        f64::from(grave.pos[1]) + config.teleportation.y_offset,
        f64::from(grave.pos[2]),
    );
    let mut state = shared.state();
    state.teleports.push(Teleport {
        player: player.get_id().to_string(),
        world: grave.world.clone(),
        dimension: grave.dimension.clone(),
        target,
        start: player.get_position(),
        ticks_left: if creative {
            1
        } else {
            i64::from(config.teleportation.required_time) * 20
        },
        invulnerable_ticks: i64::from(config.teleportation.invincibility_time) * 20,
        arrived: false,
    });
}

async fn tick_teleports(shared: &Arc<Shared>, server: &Server) {
    let config = shared.config();
    let mut teleports = std::mem::take(&mut shared.state().teleports);
    let mut keep = Vec::new();
    for mut teleport in teleports.drain(..) {
        let Some(player) =
            parse_uuid(&teleport.player).and_then(|id| server.get_player_by_uuid(id))
        else {
            shared.state().invulnerable.remove(&teleport.player);
            continue;
        };
        if teleport.ticks_left > 0 {
            teleport.ticks_left -= 1;
            if !config.teleportation.allow_movement_while_waiting
                && !is_creative(&player)
                && player.get_position() != teleport.start
            {
                send(
                    &player,
                    &config.teleportation.text.canceled,
                    &HashMap::new(),
                );
                return_cost(&config.teleportation.cost, &player).await;
                continue;
            }
            if teleport.ticks_left == 0 {
                let mut vars = HashMap::new();
                vars.insert(
                    "position".to_string(),
                    format!(
                        "{:.1}, {:.1}, {:.1}",
                        teleport.target.0, teleport.target.1, teleport.target.2
                    ),
                );
                send(&player, &config.teleportation.text.location, &vars);
                if let Some(world) = find_world(server, &teleport.world, &teleport.dimension) {
                    player
                        .teleport(
                            (
                                teleport.target.0 + 0.5,
                                teleport.target.1 + 1.0,
                                teleport.target.2 + 0.5,
                            ),
                            None,
                            None,
                            world,
                        )
                        .await;
                }
                teleport.arrived = true;
                shared.state().invulnerable.insert(teleport.player.clone());
            }
            keep.push(teleport);
        } else if teleport.invulnerable_ticks > 0 {
            teleport.invulnerable_ticks -= 1;
            keep.push(teleport);
        } else {
            shared.state().invulnerable.remove(&teleport.player);
        }
    }
    shared.state().teleports.extend(keep);
}

// ---------------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------------

struct DeathHandler(Arc<Shared>);

impl EventHandler<PlayerDeathEvent> for DeathHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerDeathEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        // The event does not carry the game rule.
        let world = event.player.get_world();
        if event.keep_inventory || world.get_game_rule_bool(GameRule::KeepInventory) == Some(true) {
            return;
        }
        let config = self.0.config();
        let cause = event.death_message.get_text();
        take_compasses(&self.0, &event.player).await;
        let created = match create_grave(&self.0, &server, &event.player, &cause).await {
            Ok(created) => created,
            Err(reason) => {
                let position = event.player.get_position();
                warn!(player = %event.player.get_name(), ?position, %reason, "No grave was made, the items drop");
                false
            }
        };
        // Left alone otherwise: the server then drops it as orbs.
        if created && config.storage.experience_type != "drop" {
            event.dropped_exp = 0;
        }
        let owner = event.player.get_id().to_string();
        {
            let mut state = self.0.state();
            state.saved.players.entry(owner).or_default().has_compass = false;
            state.dirty = true;
        }
        let _ = event_ref.set(event);
    }
}

struct JoinHandler(Arc<Shared>);

impl EventHandler<PlayerJoinEvent> for JoinHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerJoinEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        schedule_compass(
            Arc::clone(&self.0),
            event.player.get_id().to_string(),
            JOIN_COMPASS_DELAY,
            COMPASS_ATTEMPTS,
        );
    }
}

struct RespawnHandler(Arc<Shared>);

impl EventHandler<PlayerRespawnEvent> for RespawnHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerRespawnEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        schedule_compass(
            Arc::clone(&self.0),
            event.player.get_id().to_string(),
            RESPAWN_COMPASS_DELAY,
            COMPASS_ATTEMPTS,
        );
    }
}

fn grave_at(state: &State, world: &World, pos: &BlockPos) -> Option<Grave> {
    let name = world.get_name();
    let dimension = world.get_dimension();
    state
        .saved
        .graves
        .iter()
        .find(|grave| {
            grave.world == name
                && grave.dimension == dimension
                && grave.pos == [pos.x, pos.y, pos.z]
        })
        .cloned()
}

struct InteractHandler(Arc<Shared>);

impl EventHandler<PlayerInteractEvent> for InteractHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerInteractEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let player = &event.player;
        let name = player.get_id().to_string();
        match event.action {
            InteractAction::RightClickAir | InteractAction::RightClickBlock => {
                // The grave compass opens the menu.
                if let Some(stack) = player
                    .get_inventory()
                    .get_item_in_hand(pumpkin_plugin_api::common::Hand::Right)
                    && let Some(id) = compass_grave_id(&stack).await
                {
                    if config.interactions.enable_use_death_compass_to_open_gui
                        && self
                            .0
                            .state()
                            .saved
                            .graves
                            .iter()
                            .any(|grave| grave.id == id)
                    {
                        open_grave(
                            &self.0,
                            player,
                            UiKind::Grave {
                                id,
                                modify: false,
                                fetch: false,
                                back: None,
                                confirm_protect: false,
                                confirm_fetch: false,
                            },
                            0,
                        )
                        .await;
                    }
                    if event.action == InteractAction::RightClickAir {
                        return;
                    }
                }
                let Some(pos) = event.clicked_pos.clone() else {
                    return;
                };
                let world = player.get_world();
                let grave = grave_at(&self.0.state(), &world, &pos);
                let Some(grave) = grave else { return };
                if player.as_entity().is_sneaking()
                    && player
                        .get_inventory()
                        .get_item_in_hand(pumpkin_plugin_api::common::Hand::Right)
                        .is_some()
                {
                    return;
                }
                event.cancelled = true;
                let game_time = self.0.state().saved.game_time;
                if !grave.has_access(&config, game_time, &name)
                    && !(is_creative(player)
                        && has_node(player, "can_open_others", PermissionLevel::Three))
                {
                    {
                        let _ = event_ref.set(event);
                        return;
                    }
                }
                try_break(&self.0, &server, grave.id, None).await;
                let alive = self.0.state().saved.graves.iter().any(|g| g.id == grave.id);
                if alive {
                    if config.interactions.shift_and_use_quick_pickup
                        && (player.as_entity().is_sneaking()
                            || !config.interactions.enable_click_to_open_gui)
                    {
                        quick_equip(&self.0, &server, player, grave.id).await;
                    } else if !player.as_entity().is_sneaking() {
                        open_grave(
                            &self.0,
                            player,
                            UiKind::Grave {
                                id: grave.id,
                                modify: true,
                                fetch: false,
                                back: None,
                                confirm_protect: false,
                                confirm_fetch: false,
                            },
                            0,
                        )
                        .await;
                    }
                }
            }
            InteractAction::LeftClickBlock => {
                let Some(pos) = event.clicked_pos.clone() else {
                    {
                        let _ = event_ref.set(event);
                        return;
                    }
                };
                let world = player.get_world();
                let grave = grave_at(&self.0.state(), &world, &pos);
                let Some(grave) = grave else { return };
                event.cancelled = true;
                let game_time = self.0.state().saved.game_time;
                let admin = is_creative(player)
                    && has_node(player, "can_open_others", PermissionLevel::Three);
                let can_take = (!grave.require_payment
                    && grave.has_access(&config, game_time, &name))
                    || admin;
                if !can_take {
                    {
                        let _ = event_ref.set(event);
                        return;
                    }
                }
                if config.interactions.break_quick_pickup && grave.owner == name {
                    quick_equip(&self.0, &server, player, grave.id).await;
                }
                destroy_grave(&self.0, &server, grave.id, Some(&name)).await;
            }
            InteractAction::LeftClickAir => {}
        }
        let _ = event_ref.set(event);
    }
}

struct BreakHandler(Arc<Shared>);

impl EventHandler<BlockBreakEvent> for BreakHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, BlockBreakEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if event.block == GRAVE_BLOCK {
            let world_has_grave = {
                let state = self.0.state();
                state.saved.graves.iter().any(|grave| {
                    grave.pos == [event.block_pos.x, event.block_pos.y, event.block_pos.z]
                })
            };
            if world_has_grave {
                event.cancelled = true;
            }
        }
        let _ = event_ref.set(event);
    }
}

struct TickHandler(Arc<Shared>);

impl EventHandler<ServerTickEndEvent> for TickHandler {
    async fn handle(&self, server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        let tick = {
            let mut state = self.0.state();
            state.tick += 1;
            state.tick
        };
        tick_teleports(&self.0, &server).await;
        if tick % TICKS_PER_SECOND == 0 {
            second_tick(&self.0, &server, tick).await;
        }
    }
}

async fn second_tick(shared: &Arc<Shared>, server: &Server, tick: u64) {
    let config = shared.config();
    let (ids, game_time) = {
        let mut state = shared.state();
        state.saved.game_time += 1;
        (
            state
                .saved
                .graves
                .iter()
                .map(|grave| grave.id)
                .collect::<Vec<_>>(),
            state.saved.game_time,
        )
    };
    for id in ids {
        if try_break(shared, server, id, None).await {
            continue;
        }
        let grave = shared
            .state()
            .saved
            .graves
            .iter()
            .find(|grave| grave.id == id)
            .cloned();
        let Some(grave) = grave else { continue };
        let Some(world) = find_world(server, &grave.world, &grave.dimension) else {
            continue;
        };
        update_hologram(&config, &world, &grave, game_time).await;
        // The protection ending is told to the owner once.
        let protected_now = grave.is_protected(&config, game_time);
        if !protected_now
            && grave.protection_enabled
            && config.protection.non_owner_protection_time > -1
            && grave.time_left(
                &config,
                game_time,
                config.protection.non_owner_protection_time,
            ) == 0
            && let Some(owner) =
                parse_uuid(&grave.owner).and_then(|uuid| server.get_player_by_uuid(uuid))
        {
            send(
                &owner,
                &config.text.protection_ended,
                &grave.placeholders(&config, game_time).await,
            );
        }
        // Visuals come back if the chunk lost them.
        if tick % (TICKS_PER_SECOND * 10) == 0 && has_player_nearby(server, &grave) {
            let missing = grave
                .entities
                .iter()
                .any(|uuid| find_entity(&world, uuid).is_none());
            if missing {
                remove_visuals(shared, &world, &grave);
                let mut rebuilt = grave.clone();
                spawn_visuals(&config, &world, &mut rebuilt, game_time).await;
                let mut state = shared.state();
                if let Some(slot) = state.saved.graves.iter_mut().find(|g| g.id == id) {
                    slot.entities = rebuilt.entities;
                }
                state.dirty = true;
            }
            // Without its block a grave cannot be clicked.
            if is_loaded(&world, grave.pos)
                && block_name(&world, grave.pos) != GRAVE_BLOCK
                && can_replace(&world, grave.pos, config.placement.replace_any_block)
            {
                set_block(&world, grave.pos, GRAVE_BLOCK).await;
            }
        }
    }
    if tick % (TICKS_PER_SECOND * 10) == 0 {
        clear_stale_visuals(shared, server);
    }
    let dirty = shared.state().dirty;
    if dirty && tick % (TICKS_PER_SECOND * 5) == 0 {
        shared.save();
    }
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Action {
    List { modify: bool },
    Others { modify: bool },
    All { modify: bool },
    About,
    Reload,
}

struct GravesCommand {
    shared: Arc<Shared>,
    action: Action,
}

impl CommandHandler for GravesCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        let config = self.shared.config();
        let player = sender.as_player();
        match self.action {
            Action::List { modify } => {
                let Some(player) = player else {
                    return Err(CommandError::CommandFailed(TextComponent::text(
                        "Only players can use this",
                    )));
                };
                if modify && !has_node(&player, "modify", PermissionLevel::Three) {
                    return Err(CommandError::PermissionDenied);
                }
                let fetch = has_node(&player, "fetch_grave", PermissionLevel::Three);
                open_list(
                    &self.shared,
                    &server,
                    &player,
                    UiKind::List {
                        target: player.get_id().to_string(),
                        target_name: player.get_name(),
                        modify,
                        fetch,
                        all: false,
                    },
                    0,
                )
                .await;
            }
            Action::Others { modify } => {
                let Some(player) = player else {
                    return Err(CommandError::CommandFailed(TextComponent::text(
                        "Only players can use this",
                    )));
                };
                if !has_node(&player, "list_others", PermissionLevel::Three)
                    || (modify && !has_node(&player, "list_others.modify", PermissionLevel::Three))
                {
                    return Err(CommandError::PermissionDenied);
                }
                let wanted = match args.get_value("player") {
                    Arg::Simple(value) => value,
                    _ => String::new(),
                };
                let target = self
                    .shared
                    .state()
                    .saved
                    .graves
                    .iter()
                    .find(|grave| grave.owner_name.eq_ignore_ascii_case(&wanted))
                    .map(|grave| (grave.owner.clone(), grave.owner_name.clone()))
                    .or_else(|| {
                        server
                            .get_player_by_name(&wanted)
                            .map(|online| (online.get_id().to_string(), online.get_name()))
                    });
                let Some((target, target_name)) = target else {
                    player.send_system_message(
                        TextComponent::text("This player doesn't exist!"),
                        false,
                    );
                    return Ok(0);
                };
                let fetch =
                    modify && has_node(&player, "fetch_grave.others", PermissionLevel::Three);
                open_list(
                    &self.shared,
                    &server,
                    &player,
                    UiKind::List {
                        target,
                        target_name,
                        modify,
                        fetch,
                        all: false,
                    },
                    0,
                )
                .await;
            }
            Action::All { modify } => {
                let Some(player) = player else {
                    return Err(CommandError::CommandFailed(TextComponent::text(
                        "Only players can use this",
                    )));
                };
                if !has_node(&player, "list_others", PermissionLevel::Three)
                    || (modify && !has_node(&player, "list_others.modify", PermissionLevel::Three))
                {
                    return Err(CommandError::PermissionDenied);
                }
                let fetch =
                    modify && has_node(&player, "fetch_grave.others", PermissionLevel::Three);
                open_list(
                    &self.shared,
                    &server,
                    &player,
                    UiKind::List {
                        target: String::new(),
                        target_name: String::new(),
                        modify,
                        fetch,
                        all: true,
                    },
                    0,
                )
                .await;
            }
            Action::About => {
                sender.send_message(TextComponent::text(
                    "Universal Graves 3.13.0+26.3 (Pumpkin port)",
                ));
                let _ = config;
            }
            Action::Reload => {
                if player
                    .as_ref()
                    .is_some_and(|player| !has_node(player, "reload", PermissionLevel::Four))
                {
                    return Err(CommandError::PermissionDenied);
                }
                let reloaded = load_config(&self.shared.data_dir);
                *self
                    .shared
                    .config
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = reloaded;
                sender.send_message(TextComponent::text("Reloaded config!"));
            }
        }
        Ok(1)
    }
}

fn player_arg() -> CommandNode {
    CommandNode::argument(
        "player",
        &pumpkin_plugin_api::command::ArgumentType::String(
            pumpkin_plugin_api::command::StringType::SingleWord,
        ),
    )
}

fn handler(shared: &Arc<Shared>, action: Action) -> GravesCommand {
    GravesCommand {
        shared: Arc::clone(shared),
        action,
    }
}

fn register_permission(
    context: &Context,
    node: &str,
    description: &str,
    default: permission::PermissionDefault,
) {
    let permission = permission::Permission {
        node: format!("{PLUGIN_NAME}:{node}"),
        description: description.into(),
        default,
        children: vec![],
    };
    if let Err(error) = context.register_permission(&permission) {
        warn!(%error, node, "Could not register a permission");
    }
}

// ---------------------------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------------------------

struct GravesPlugin {
    shared: OnceLock<Arc<Shared>>,
}

impl Plugin for GravesPlugin {
    fn new() -> Self {
        Self {
            shared: OnceLock::new(),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "universal-graves".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Patbox (UniversalGraves)".into(), "Jeff".into()],
            description: "Server side port of UniversalGraves 3.13.0+26.3".into(),
            dependencies: vec![],
            permissions: vec![
                pumpkin_plugin_api::permissions::FS_READ_DATA.into(),
                pumpkin_plugin_api::permissions::FS_WRITE_DATA.into(),
            ],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let data_dir = PathBuf::from(context.get_data_folder());
        if let Err(error) = fs::create_dir_all(&data_dir) {
            warn!(path = %data_dir.display(), %error, "Could not create the graves data folder");
        }
        let config = load_config(&data_dir);
        let state = State {
            saved: load_saved(&data_dir),
            ..State::default()
        };
        info!(graves = state.saved.graves.len(), "Universal Graves loaded");
        let shared = Arc::new(Shared {
            data_dir,
            config: Mutex::new(config),
            state: Mutex::new(state),
        });
        let _ = self.shared.set(Arc::clone(&shared));

        let op = |level| permission::PermissionDefault::Op(level);
        register_permission(
            &context,
            "list",
            "List your own graves",
            permission::PermissionDefault::Allow,
        );
        register_permission(
            &context,
            "modify",
            "Take items out of your graves in the menu",
            op(PermissionLevel::Three),
        );
        register_permission(
            &context,
            "list_others",
            "List the graves of others",
            op(PermissionLevel::Three),
        );
        register_permission(
            &context,
            "list_others.modify",
            "Modify the graves of others",
            op(PermissionLevel::Three),
        );
        register_permission(
            &context,
            "reload",
            "Reload the config",
            op(PermissionLevel::Four),
        );
        register_permission(
            &context,
            "fetch_grave",
            "Move a grave to your location",
            op(PermissionLevel::Three),
        );
        register_permission(
            &context,
            "fetch_grave.others",
            "Move the grave of another player",
            op(PermissionLevel::Three),
        );
        register_permission(
            &context,
            "can_open_others",
            "Open graves of others in creative",
            op(PermissionLevel::Three),
        );
        register_permission(
            &context,
            "can_unlock_remotely",
            "Unlock a grave from the menu",
            op(PermissionLevel::Three),
        );
        register_permission(
            &context,
            "can_remove_protection_remotely",
            "Remove protection from the menu",
            op(PermissionLevel::Three),
        );
        register_permission(
            &context,
            "can_break_remotely",
            "Break a grave from the menu",
            op(PermissionLevel::Three),
        );

        let command = Command::new(&["graves".to_string()], "Universal Graves")
            .execute(handler(&shared, Action::List { modify: false }))
            .then(
                CommandNode::literal("modify")
                    .execute(handler(&shared, Action::List { modify: true })),
            )
            .then(
                CommandNode::literal("player").then(
                    player_arg()
                        .execute(handler(&shared, Action::Others { modify: false }))
                        .then(
                            CommandNode::literal("modify")
                                .execute(handler(&shared, Action::Others { modify: true })),
                        ),
                ),
            )
            .then(
                CommandNode::literal("all")
                    .execute(handler(&shared, Action::All { modify: false }))
                    .then(
                        CommandNode::literal("modify")
                            .execute(handler(&shared, Action::All { modify: true })),
                    ),
            )
            .then(CommandNode::literal("about").execute(handler(&shared, Action::About)))
            .then(CommandNode::literal("reload").execute(handler(&shared, Action::Reload)));
        context
            .register_command(command, format!("{PLUGIN_NAME}:list"))
            .await;

        macro_rules! handler {
            ($handler:expr, $priority:expr, $blocking:expr) => {
                context.register_event_handler($handler, $priority, $blocking);
            };
        }
        handler!(
            DeathHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            JoinHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true
        );
        handler!(
            RespawnHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true
        );
        handler!(
            InteractHandler(Arc::clone(&shared)),
            EventPriority::High,
            true
        );
        handler!(
            BreakHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            ClickHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true
        );
        handler!(
            CloseHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false
        );
        handler!(
            TickHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false
        );
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        if let Some(shared) = self.shared.get() {
            shared.save();
        }
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(GravesPlugin);
