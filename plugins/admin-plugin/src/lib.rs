//! Admin toolkit: block history with rollback (CoreProtect style), inventory and ender chest
//! inspection with wipe buttons, player snapshots and player data.
//!
//! Block changes are appended to `log-<week>.jsonl` in the plugin data folder. A rollback only
//! flips blocks and marks the entries in `rolled.json`, so `restore` can put them back.

mod components;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Screen, Server,
    command::{
        Arg, Command, CommandError, CommandNode, CommandSender, CommandSuggestion,
        CommandSuggestions, ConsumedArgs, SuggestionRequest,
    },
    commands::{CommandHandler, CommandSuggestionHandler},
    common::{BlockPos, ClickType},
    data_components::DataComponent,
    events::{
        BlockBreakEvent, BlockBurnEvent, BlockPlaceEvent, EntityExplodeEvent, EventHandler,
        EventPriority, EventRef, InventoryClickEvent, InventoryCloseEvent, PlayerDeathEvent,
        PlayerInteractEvent, PlayerJoinEvent, PlayerLeaveEvent, ServerTickEndEvent,
    },
    events_wit::InteractAction,
    gui::Gui,
    item_stack::ItemStack,
    permission::{self, PermissionLevel},
    player::Player,
    scheduler::schedule_delayed_task,
    text::TextComponent,
    world::World,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

const PLUGIN_NAME: &str = "admin";
const MAIN_SLOTS: u32 = 36;
const BATCH: usize = 1500;
const HISTORY_LINES: usize = 40;
const MAX_ROLLBACK: usize = 500_000;
const SNAPSHOT_KEEP: usize = 20;
const FLUSH_TICKS: u32 = 100;
/// How often the last seen time and place of online players reach the disk.
const SEEN_SECS: u64 = 60;
const WEEK: u64 = 604_800;
const FLAGS: pumpkin_plugin_api::wit::pumpkin::plugin::world::BlockFlags =
    pumpkin_plugin_api::wit::pumpkin::plugin::world::BlockFlags::NOTIFY_LISTENERS;

// ---------------------------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    i: u64,
    t: u64,
    w: String,
    d: String,
    x: i32,
    y: i32,
    z: i32,
    p: String,
    u: String,
    /// `b` break, `p` place.
    a: String,
    bs: u16,
    bn: String,
    ns: u16,
    nn: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    nbt: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredItem {
    id: String,
    count: u8,
    components: Vec<(String, Vec<u8>)>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    t: u64,
    reason: String,
    world: String,
    pos: [i32; 3],
    /// 36 main slots, boots, leggings, chest plate, helmet, offhand.
    inv: Vec<Option<StoredItem>>,
    ender: Vec<Option<StoredItem>>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct PlayerRecord {
    name: String,
    first_seen: u64,
    last_seen: u64,
    joins: u32,
    world: String,
    pos: [i32; 3],
    ip: String,
}

#[derive(Default)]
struct State {
    buffer: Vec<Entry>,
    rolled: HashSet<u64>,
    players: HashMap<String, PlayerRecord>,
    inspecting: HashSet<String>,
    /// Last block each player right clicked: the container they have open.
    containers: HashMap<String, (String, String, [i32; 3])>,
    /// Last inspected block per player, so a break after a click does not show it twice.
    last_inspect: HashMap<String, [i32; 3]>,
    ticks: u32,
    dirty_rolled: bool,
    dirty_players: bool,
    /// Online players were seen again since `players_saved`.
    players_seen: bool,
    players_saved: u64,
    /// Snapshots that are not in their files yet, by player.
    snapshots: Vec<(String, Snapshot)>,
}

struct Shared {
    state: Mutex<State>,
    data_dir: PathBuf,
    last_id: AtomicU64,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn next_id(&self) -> u64 {
        let now = now_secs() * 1_000_000 + u64::from(subsec_micros());
        let mut last = self.last_id.load(Ordering::Relaxed);
        loop {
            let id = now.max(last + 1);
            match self
                .last_id
                .compare_exchange(last, id, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return id,
                Err(actual) => last = actual,
            }
        }
    }

    fn log(&self, mut entry: Entry) {
        entry.i = self.next_id();
        entry.t = now_secs();
        self.state().buffer.push(entry);
    }

    fn flush(&self) {
        let (entries, rolled, players) = {
            let mut state = self.state();
            let entries = std::mem::take(&mut state.buffer);
            let rolled = std::mem::take(&mut state.dirty_rolled)
                .then(|| serde_json::to_string(&state.rolled.iter().collect::<Vec<_>>()));
            let now = now_secs();
            let seen = state.players_seen && now.saturating_sub(state.players_saved) >= SEEN_SECS;
            let players = (state.dirty_players || seen).then(|| {
                state.dirty_players = false;
                state.players_seen = false;
                state.players_saved = now;
                serde_json::to_string(&state.players)
            });
            (entries, rolled, players)
        };
        if !entries.is_empty() {
            use std::io::Write;
            let mut by_file: HashMap<u64, String> = HashMap::new();
            for entry in &entries {
                if let Ok(line) = serde_json::to_string(entry) {
                    let text = by_file.entry(entry.t / WEEK).or_default();
                    text.push_str(&line);
                    text.push('\n');
                }
            }
            for (week, text) in by_file {
                let path = self.data_dir.join(format!("log-{week}.jsonl"));
                match fs::OpenOptions::new().create(true).append(true).open(&path) {
                    Ok(mut file) => {
                        if let Err(error) = file.write_all(text.as_bytes()) {
                            warn!(%error, "Could not write the block log");
                        }
                    }
                    Err(error) => warn!(%error, "Could not open the block log"),
                }
            }
        }
        if let Some(Ok(rolled)) = rolled {
            let _ = fs::write(self.data_dir.join("rolled.json"), rolled);
        }
        if let Some(Ok(players)) = players {
            let _ = fs::write(self.data_dir.join("players.json"), players);
        }
    }

    /// Reads entries newest first, from the buffer and the log files, until `since` is passed.
    fn scan(&self, since: u64, mut visit: impl FnMut(&Entry) -> bool) {
        let buffered: Vec<Entry> = self.state().buffer.iter().rev().cloned().collect();
        for entry in &buffered {
            if entry.t < since || !visit(entry) {
                return;
            }
        }
        let mut weeks: Vec<u64> = fs::read_dir(&self.data_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|file| {
                let name = file.file_name().into_string().ok()?;
                name.strip_prefix("log-")?
                    .strip_suffix(".jsonl")?
                    .parse()
                    .ok()
            })
            .collect();
        weeks.sort_unstable_by(|a, b| b.cmp(a));
        for week in weeks {
            if (week + 1) * WEEK < since {
                break;
            }
            let Ok(text) = fs::read_to_string(self.data_dir.join(format!("log-{week}.jsonl")))
            else {
                continue;
            };
            for line in text.lines().rev() {
                let Ok(entry) = serde_json::from_str::<Entry>(line) else {
                    continue;
                };
                if entry.t < since {
                    break;
                }
                if !visit(&entry) {
                    return;
                }
            }
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn subsec_micros() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.subsec_micros())
}

fn ago(secs: u64) -> String {
    let diff = now_secs().saturating_sub(secs);
    match diff {
        0..=59 => format!("{diff}s"),
        60..=3599 => format!("{}m", diff / 60),
        3600..=86399 => format!("{:.1}h", diff as f64 / 3600.0),
        _ => format!("{:.1}d", diff as f64 / 86400.0),
    }
}

/// `1d2h30m10s`, a bare number counts as hours.
async fn parse_duration(text: &str) -> Option<u64> {
    let mut total = 0;
    let mut number = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
        } else {
            let value: u64 = number.parse().ok()?;
            number.clear();
            total += value
                * match c {
                    'w' => 604_800,
                    'd' => 86_400,
                    'h' => 3_600,
                    'm' => 60,
                    's' => 1,
                    _ => return None,
                };
        }
    }
    if !number.is_empty() {
        total += number.parse::<u64>().ok()? * 3_600;
    }
    Some(total)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .filter_map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok())
        .collect()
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

fn msg(text: impl Into<String>) -> TextComponent {
    TextComponent::text(&text.into())
}

fn say(sender: &CommandSender, text: impl Into<String>) {
    sender.send_message(msg(text));
}

/// A node granted through the roles plugin, or operator level 3 when nobody set the node.
fn has_node(sender: &CommandSender, node: &str) -> bool {
    sender.as_player().is_none_or(|player| {
        match player.has_permission_set(&format!("{PLUGIN_NAME}:{node}")) {
            Some(value) => value,
            None => player.get_permission_level() >= PermissionLevel::Three,
        }
    })
}

fn short(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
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

async fn is_blank(stack: &ItemStack) -> bool {
    stack.get_count().await == 0 || item_id(stack).await == "minecraft:air"
}

/// The stack, unless it is empty.
async fn filled(stack: Option<&ItemStack>) -> Option<&ItemStack> {
    let stack = stack?;
    (!is_blank(stack).await).then_some(stack)
}

async fn store_item(stack: &Option<ItemStack>) -> Option<StoredItem> {
    let stack = filled(stack.as_ref()).await?;
    let components = stack
        .get_components()
        .await
        .into_iter()
        .filter_map(|value| {
            component_name(value.component).map(|name| (name.to_string(), value.value))
        })
        .collect();
    Some(StoredItem {
        id: item_id(stack).await,
        count: stack.get_count().await,
        components,
    })
}

async fn restore_item(item: &Option<StoredItem>) -> Option<ItemStack> {
    let item = item.as_ref()?;
    let stack = ItemStack::new(&item.id, item.count);
    for (name, value) in &item.components {
        if let Some(component) = component_by_name(name) {
            stack.set_component(component, value.to_vec()).await;
        }
    }
    Some(stack)
}

async fn store_items(stacks: &[Option<ItemStack>]) -> Vec<Option<StoredItem>> {
    let mut items = Vec::with_capacity(stacks.len());
    for stack in stacks {
        items.push(store_item(stack).await);
    }
    items
}

async fn restore_items(items: &[Option<StoredItem>]) -> Items {
    let mut stacks = Vec::with_capacity(items.len());
    for item in items {
        stacks.push(restore_item(item).await);
    }
    stacks
}

/// Main slots 0..36 then boots, leggings, chest plate, helmet, offhand.
fn read_inventory(player: &Player) -> Vec<Option<ItemStack>> {
    let inventory = player.get_inventory();
    let main = inventory.as_inventory();
    let mut items: Vec<Option<ItemStack>> =
        (0..MAIN_SLOTS).map(|slot| main.get_item(slot)).collect();
    items.push(inventory.get_boots());
    items.push(inventory.get_leggings());
    items.push(inventory.get_chestplate());
    items.push(inventory.get_helmet());
    items.push(inventory.get_off_hand());
    items
}

async fn write_inventory(player: &Player, items: Vec<Option<ItemStack>>) {
    let inventory = player.get_inventory();
    let main = inventory.as_inventory();
    let mut items = items.into_iter();
    for slot in 0..MAIN_SLOTS {
        main.set_item(slot, items.next().flatten()).await;
    }
    inventory.set_boots(items.next().flatten()).await;
    inventory.set_leggings(items.next().flatten()).await;
    inventory.set_chestplate(items.next().flatten()).await;
    inventory.set_helmet(items.next().flatten()).await;
    inventory.set_off_hand(items.next().flatten()).await;
}

fn read_ender(player: &Player) -> Vec<Option<ItemStack>> {
    (0..27u8)
        .map(|slot| player.get_ender_chest_item(slot))
        .collect()
}

async fn snapshot(shared: &Shared, player: &Player, reason: &str) {
    let (x, y, z) = player.get_position();
    save_snapshot(
        shared,
        &player.get_id().to_string(),
        reason,
        &player.get_world().get_name(),
        [x as i32, y as i32, z as i32],
        &read_inventory(player),
        &read_ender(player),
    )
    .await;
}

/// Snapshot of a player that may be offline.
async fn snapshot_target(shared: &Shared, server: &Server, uuid: &str, reason: &str) {
    let (world, pos) = shared
        .state()
        .players
        .get(uuid)
        .map(|record| (record.world.clone(), record.pos))
        .unwrap_or_default();
    save_snapshot(
        shared,
        uuid,
        reason,
        &world,
        pos,
        &target_inventory(server, uuid).unwrap_or_default(),
        &target_ender(server, uuid).unwrap_or_default(),
    )
    .await;
}

async fn save_snapshot(
    shared: &Shared,
    uuid: &str,
    reason: &str,
    world: &str,
    pos: [i32; 3],
    inv: &Items,
    ender: &Items,
) {
    let snap = Snapshot {
        t: now_secs(),
        reason: reason.to_string(),
        world: world.to_string(),
        pos,
        inv: store_items(inv).await,
        ender: store_items(ender).await,
    };
    // The file holds every kept snapshot and is rewritten whole, which a join or a death should
    // not wait for.
    let first = {
        let mut state = shared.state();
        state.snapshots.push((uuid.to_string(), snap));
        state.snapshots.len() == 1
    };
    if first {
        schedule_delayed_task(1, |_| async {
            if let Some(shared) = SHARED.get() {
                write_snapshots(shared);
            }
        });
    }
}

fn write_snapshots(shared: &Shared) {
    let snapshots = std::mem::take(&mut shared.state().snapshots);
    for (uuid, snap) in snapshots {
        write_snapshot(shared, &uuid, snap);
    }
}

fn write_snapshot(shared: &Shared, uuid: &str, snap: Snapshot) {
    let path = shared
        .data_dir
        .join("snapshots")
        .join(format!("{uuid}.json"));
    let mut list: Vec<Snapshot> = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    list.push(snap);
    if list.len() > SNAPSHOT_KEEP {
        let drop = list.len() - SNAPSHOT_KEEP;
        list.drain(..drop);
    }
    if let Ok(text) = serde_json::to_string(&list) {
        let _ = fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
        let _ = fs::write(path, text);
    }
}

fn load_snapshots(shared: &Shared, uuid: &str) -> Vec<Snapshot> {
    write_snapshots(shared);
    fs::read_to_string(
        shared
            .data_dir
            .join("snapshots")
            .join(format!("{uuid}.json")),
    )
    .ok()
    .and_then(|text| serde_json::from_str(&text).ok())
    .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Block log
// ---------------------------------------------------------------------------------------------

fn block_pos(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos { x, y, z }
}

fn find_world(server: &Server, name: &str, dimension: &str) -> Option<World> {
    server
        .get_all_worlds()
        .into_iter()
        .find(|world| world.get_name() == name && world.get_dimension() == dimension)
}

struct BreakHandler(Arc<Shared>);

impl EventHandler<BlockBreakEvent> for BreakHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, BlockBreakEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let Some(player) = event.player.as_ref() else {
            return;
        };
        let uuid = player.get_id().to_string();
        let world = player.get_world();
        let pos = event.block_pos;
        if self.0.state().inspecting.contains(&uuid) {
            event.cancelled = true;
            show_history_once(&self.0, player, &world, pos).await;
            {
                let _ = event_ref.set(event);
                return;
            }
        }
        let state = world.get_block_state_id(pos);
        let nbt = world
            .get_block_entity_nbt(pos)
            .map(|bytes| hex(&bytes))
            .unwrap_or_default();
        self.0.log(Entry {
            i: 0,
            t: 0,
            w: world.get_name(),
            d: world.get_dimension(),
            x: pos.x,
            y: pos.y,
            z: pos.z,
            p: player.get_name(),
            u: uuid,
            a: "b".into(),
            bs: state,
            bn: event.block.clone(),
            ns: 0,
            nn: "minecraft:air".into(),
            nbt,
        });
        let _ = event_ref.set(event);
    }
}

struct PlaceHandler(Arc<Shared>);

impl EventHandler<BlockPlaceEvent> for PlaceHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, BlockPlaceEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let player = &event.player;
        let uuid = player.get_id().to_string();
        let world = player.get_world();
        let pos = event.block_pos;
        if self.0.state().inspecting.contains(&uuid) {
            event.cancelled = true;
            show_history_once(&self.0, player, &world, pos).await;
            {
                let _ = event_ref.set(event);
                return;
            }
        }
        let before = world.get_block_state_id(pos);
        let before_name = world.get_block(pos).name;
        let shared = Arc::clone(&self.0);
        let name = player.get_name();
        let placed = event.block_placed.clone();
        let slot = Mutex::new(Some((name, uuid, before_name, placed)));
        schedule_delayed_task(1, move |server| async move {
            let Some((name, uuid, before_name, placed)) =
                slot.lock().ok().and_then(|mut guard| guard.take())
            else {
                return;
            };
            let Some(world) = find_world(&server, &world.get_name(), &world.get_dimension()) else {
                return;
            };
            let after = world.get_block_state_id(pos);
            if after == before {
                return;
            }
            shared.log(Entry {
                i: 0,
                t: 0,
                w: world.get_name(),
                d: world.get_dimension(),
                x: pos.x,
                y: pos.y,
                z: pos.z,
                p: name,
                u: uuid,
                a: "p".into(),
                bs: before,
                bn: before_name,
                ns: after,
                nn: placed,
                nbt: String::new(),
            });
        });
        let _ = event_ref.set(event);
    }
}

struct BurnHandler(Arc<Shared>);

impl EventHandler<BlockBurnEvent> for BurnHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, BlockBurnEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        if event.cancelled {
            return;
        }
        let world = &event.target_world;
        let pos = event.block_pos;
        self.0.log(Entry {
            i: 0,
            t: 0,
            w: world.get_name(),
            d: world.get_dimension(),
            x: pos.x,
            y: pos.y,
            z: pos.z,
            p: "#fire".into(),
            u: String::new(),
            a: "f".into(),
            bs: world.get_block_state_id(pos),
            bn: event.block.clone(),
            ns: 0,
            nn: "minecraft:air".into(),
            nbt: String::new(),
        });
    }
}

/// Explosions do not say which blocks they take, so the blocks around the blast are read before
/// and after it and every difference is logged.
struct ExplodeHandler(Arc<Shared>);

impl EventHandler<EntityExplodeEvent> for ExplodeHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, EntityExplodeEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        if event.cancelled {
            return;
        }
        let world = &event.target_world;
        let (cx, cy, cz) = event.position;
        let reach = (f64::from(event.yield_rate) * 1.3 + 1.5).clamp(3.0, 11.0);
        let radius = reach.ceil() as i32;
        let (bx, by, bz) = (cx.floor() as i32, cy.floor() as i32, cz.floor() as i32);
        let mut before: Vec<(BlockPos, u16, String)> = Vec::new();
        let mut names: HashMap<u16, String> = HashMap::new();
        for dx in -radius..=radius {
            for dy in -radius..=radius {
                for dz in -radius..=radius {
                    if f64::from(dx * dx + dy * dy + dz * dz) > reach * reach {
                        continue;
                    }
                    let pos = block_pos(bx + dx, by + dy, bz + dz);
                    let state = world.get_block_state_id(pos);
                    if state == 0 {
                        continue;
                    }
                    let name = names
                        .entry(state)
                        .or_insert_with(|| world.get_block(pos).name)
                        .clone();
                    if name != "minecraft:air"
                        && name != "minecraft:cave_air"
                        && name != "minecraft:void_air"
                    {
                        before.push((pos, state, name));
                    }
                }
            }
        }
        let shared = Arc::clone(&self.0);
        let (name, dim) = (world.get_name(), world.get_dimension());
        let slot = Mutex::new(Some(before));
        schedule_delayed_task(1, move |server| async move {
            let Some(before) = slot.lock().ok().and_then(|mut guard| guard.take()) else {
                return;
            };
            let Some(world) = find_world(&server, &name, &dim) else {
                return;
            };
            for (pos, state, block) in before {
                let after = world.get_block_state_id(pos);
                if after == state {
                    continue;
                }
                shared.log(Entry {
                    i: 0,
                    t: 0,
                    w: name.clone(),
                    d: dim.clone(),
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    p: "#explosion".into(),
                    u: String::new(),
                    a: "x".into(),
                    bs: state,
                    bn: block,
                    ns: after,
                    nn: world.get_block(pos).name,
                    nbt: String::new(),
                });
            }
        });
    }
}

fn container_size(screen: &Screen) -> Option<i16> {
    Some(match screen {
        Screen::Generic9x1 => 9,
        Screen::Generic9x2 => 18,
        Screen::Generic9x3 | Screen::ShulkerBox => 27,
        Screen::Generic9x4 => 36,
        Screen::Generic9x5 => 45,
        Screen::Generic9x6 => 54,
        Screen::Generic3x3 | Screen::Crafter3x3 => 9,
        Screen::Hopper | Screen::BrewingStand => 5,
        Screen::Furnace
        | Screen::BlastFurnace
        | Screen::Smoker
        | Screen::Anvil
        | Screen::Grindstone
        | Screen::CartographyTable => 3,
        Screen::Smithing | Screen::Loom => 4,
        Screen::Enchantment | Screen::Stonecutter => 2,
        Screen::Lectern | Screen::Beacon => 1,
        Screen::Crafting | Screen::Merchant | Screen::Jukebox => return None,
    })
}

fn screen_name(screen: &Screen) -> &'static str {
    match screen {
        Screen::Generic9x1
        | Screen::Generic9x2
        | Screen::Generic9x3
        | Screen::Generic9x4
        | Screen::Generic9x5
        | Screen::Generic9x6 => "chest",
        Screen::ShulkerBox => "shulker box",
        Screen::Generic3x3 => "dispenser",
        Screen::Crafter3x3 => "crafter",
        Screen::Hopper => "hopper",
        Screen::BrewingStand => "brewing stand",
        Screen::Furnace => "furnace",
        Screen::BlastFurnace => "blast furnace",
        Screen::Smoker => "smoker",
        Screen::Anvil => "anvil",
        Screen::Grindstone => "grindstone",
        Screen::CartographyTable => "cartography table",
        Screen::Smithing => "smithing table",
        Screen::Loom => "loom",
        Screen::Enchantment => "enchanting table",
        Screen::Stonecutter => "stonecutter",
        Screen::Lectern => "lectern",
        Screen::Beacon => "beacon",
        Screen::Jukebox => "jukebox",
        Screen::Crafting | Screen::Merchant => "crafting",
    }
}

/// Logs what moves in or out of the container a player has open. Counts of clicks that merge or
/// split stacks are the stack sizes involved, not exact.
async fn log_container_click(shared: &Shared, event: &InventoryClickEvent) {
    let Some(screen) = event.window_type.as_ref() else {
        return;
    };
    let Some(size) = container_size(screen) else {
        return;
    };
    let uuid = event.player.get_id().to_string();
    let Some((world, dim, pos)) = shared.state().containers.get(&uuid).cloned() else {
        return;
    };
    let clicked = filled(event.clicked_item.as_ref()).await;
    let cursor = filled(event.cursor.as_ref()).await;
    let inside = event.raw_slot >= 0 && event.raw_slot < size;
    let shift = matches!(
        event.click_type,
        ClickType::ShiftLeft | ClickType::ShiftRight
    );
    let mut moves: Vec<(&str, String, u8)> = Vec::new();
    if inside {
        match (clicked, cursor, shift) {
            (Some(item), _, true) => {
                moves.push(("ct", item_id(item).await, item.get_count().await))
            }
            (Some(item), None, false) => match event.click_type {
                ClickType::Right => moves.push((
                    "ct",
                    item_id(item).await,
                    item.get_count().await.div_ceil(2),
                )),
                ClickType::Drop => moves.push(("ct", item_id(item).await, 1)),
                _ => moves.push(("ct", item_id(item).await, item.get_count().await)),
            },
            (None, Some(item), false) => {
                let count = if event.click_type == ClickType::Right {
                    1
                } else {
                    item.get_count().await
                };
                moves.push(("cp", item_id(item).await, count));
            }
            (Some(old), Some(new), false) => {
                if item_id(old).await == item_id(new).await {
                    let count = if event.click_type == ClickType::Right {
                        1
                    } else {
                        new.get_count().await
                    };
                    moves.push(("cp", item_id(new).await, count));
                } else {
                    moves.push(("ct", item_id(old).await, old.get_count().await));
                    moves.push(("cp", item_id(new).await, new.get_count().await));
                }
            }
            _ => {}
        }
    } else if shift && let Some(item) = clicked {
        moves.push(("cp", item_id(item).await, item.get_count().await));
    }
    for (action, item, count) in moves {
        shared.log(Entry {
            i: 0,
            t: 0,
            w: world.clone(),
            d: dim.clone(),
            x: pos[0],
            y: pos[1],
            z: pos[2],
            p: event.player.get_name(),
            u: uuid.clone(),
            a: action.into(),
            bs: 0,
            bn: item,
            ns: u16::from(count),
            nn: screen_name(screen).into(),
            nbt: String::new(),
        });
    }
}

struct InteractHandler(Arc<Shared>);

impl EventHandler<PlayerInteractEvent> for InteractHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerInteractEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if event.action != InteractAction::RightClickBlock
            && event.action != InteractAction::LeftClickBlock
        {
            return;
        }
        let Some(pos) = event.clicked_pos else {
            return;
        };
        let uuid = event.player.get_id().to_string();
        let world = event.player.get_world();
        if self.0.state().inspecting.contains(&uuid) {
            // Any click shows the history and does nothing else, so chests and anvils stay shut.
            event.cancelled = true;
            self.0
                .state()
                .last_inspect
                .insert(uuid, [pos.x, pos.y, pos.z]);
            show_history(&self.0, &event.player, &world, pos).await;
        } else if event.action == InteractAction::RightClickBlock {
            self.0.state().containers.insert(
                uuid,
                (
                    world.get_name(),
                    world.get_dimension(),
                    [pos.x, pos.y, pos.z],
                ),
            );
        }
        let _ = event_ref.set(event);
    }
}

async fn show_history_once(shared: &Shared, player: &Player, world: &World, pos: BlockPos) {
    let uuid = player.get_id().to_string();
    if shared.state().last_inspect.get(&uuid) == Some(&[pos.x, pos.y, pos.z]) {
        return;
    }
    shared
        .state()
        .last_inspect
        .insert(uuid, [pos.x, pos.y, pos.z]);
    show_history(shared, player, world, pos).await;
}

async fn show_history(shared: &Shared, player: &Player, world: &World, pos: BlockPos) {
    let (name, dim) = (world.get_name(), world.get_dimension());
    let mut rows = Vec::new();
    let rolled = shared.state().rolled.clone();
    shared.scan(0, |entry| {
        if entry.x == pos.x
            && entry.y == pos.y
            && entry.z == pos.z
            && entry.w == name
            && entry.d == dim
        {
            rows.push(entry.clone());
        }
        rows.len() < HISTORY_LINES
    });
    player.send_system_message(
        msg(format!(
            "--- history of {} {} {} (newest first) ---",
            pos.x, pos.y, pos.z
        )),
        false,
    );
    if rows.is_empty() {
        player.send_system_message(msg("No history here."), false);
    }
    for entry in rows {
        player.send_system_message(msg(describe(&entry, rolled.contains(&entry.i))), false);
    }
}

fn is_block_entry(entry: &Entry) -> bool {
    matches!(entry.a.as_str(), "b" | "p" | "x" | "f")
}

fn describe(entry: &Entry, rolled: bool) -> String {
    let what = match entry.a.as_str() {
        "b" => format!("broke {}", short(&entry.bn)),
        "p" => format!("placed {}", short(&entry.nn)),
        "x" => format!("had {} blown up", short(&entry.bn)),
        "f" => format!("had {} burn", short(&entry.bn)),
        "ct" => format!(
            "took {} {} out of {}",
            entry.ns,
            short(&entry.bn),
            short(&entry.nn)
        ),
        "cp" => format!(
            "put {} {} into {}",
            entry.ns,
            short(&entry.bn),
            short(&entry.nn)
        ),
        other => other.to_string(),
    };
    format!(
        "{} ago: {} {} at {} {} {}{}",
        ago(entry.t),
        entry.p,
        what,
        entry.x,
        entry.y,
        entry.z,
        if rolled { " (rolled back)" } else { "" }
    )
}

// ---------------------------------------------------------------------------------------------
// Query filters
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Filter {
    user: Option<String>,
    time: u64,
    radius: Option<i32>,
    action: Option<String>,
    block: Option<String>,
    all_worlds: bool,
}

async fn parse_filter(tokens: &[&str]) -> Result<Filter, String> {
    let mut filter = Filter::default();
    for token in tokens {
        let (key, value) = token
            .split_once(':')
            .ok_or_else(|| format!("Unknown option: {token}"))?;
        match key {
            "u" | "user" => filter.user = Some(value.to_lowercase()),
            "t" | "time" => {
                filter.time = parse_duration(value)
                    .await
                    .ok_or("Bad time, use for example 1h30m")?
            }
            "r" | "radius" => {
                if value == "global" {
                    filter.all_worlds = true;
                } else {
                    filter.radius = Some(value.parse().map_err(|_| "Bad radius")?);
                }
            }
            "a" | "action" => filter.action = Some(value.to_string()),
            "b" | "block" => filter.block = Some(value.to_string()),
            _ => return Err(format!("Unknown option: {token}")),
        }
    }
    Ok(filter)
}

struct Origin {
    world: String,
    dim: String,
    x: i32,
    z: i32,
}

fn origin(sender: &CommandSender) -> Option<Origin> {
    let world = sender.world()?;
    let (x, _, z) = sender.position()?;
    Some(Origin {
        world: world.get_name(),
        dim: world.get_dimension(),
        x: x as i32,
        z: z as i32,
    })
}

fn matches(filter: &Filter, origin: Option<&Origin>, entry: &Entry) -> bool {
    if let Some(user) = &filter.user
        && !entry.p.to_lowercase().contains(user.as_str())
    {
        return false;
    }
    if let Some(action) = &filter.action {
        let wanted: &[&str] = match action.as_str() {
            "break" | "b" | "remove" => &["b"],
            "place" | "p" => &["p"],
            "explode" | "x" | "explosion" => &["x"],
            "burn" | "f" | "fire" => &["f"],
            "container" | "c" => &["ct", "cp"],
            "take" => &["ct"],
            "put" => &["cp"],
            _ => &[],
        };
        if !wanted.contains(&entry.a.as_str()) {
            return false;
        }
    }
    if let Some(block) = &filter.block {
        let block = short(block);
        if short(&entry.bn) != block && short(&entry.nn) != block {
            return false;
        }
    }
    if let (Some(radius), Some(origin)) = (filter.radius, origin) {
        if entry.w != origin.world || entry.d != origin.dim {
            return false;
        }
        if (entry.x - origin.x).abs() > radius || (entry.z - origin.z).abs() > radius {
            return false;
        }
    } else if !filter.all_worlds
        && let Some(origin) = origin
        && filter.radius.is_none()
        && filter.user.is_none()
        && (entry.w != origin.world || entry.d != origin.dim)
    {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------------------------
// Rollback and restore
// ---------------------------------------------------------------------------------------------

fn apply_batch(
    shared: Arc<Shared>,
    mut todo: Vec<Entry>,
    rollback: bool,
    done: usize,
    sender: Option<String>,
) {
    let total = done + todo.len();
    let take = todo.len().min(BATCH);
    let batch: Vec<Entry> = todo.drain(..take).collect();
    let rest = todo;
    let slot = Mutex::new(Some((shared, rest, sender)));
    schedule_delayed_task(1, move |server| async move {
        let Some((shared, rest, sender)) = slot.lock().ok().and_then(|mut guard| guard.take())
        else {
            return;
        };
        for entry in &batch {
            let Some(world) = find_world(&server, &entry.w, &entry.d) else {
                continue;
            };
            let pos = block_pos(entry.x, entry.y, entry.z);
            let (state, nbt) = if rollback {
                (entry.bs, entry.nbt.as_str())
            } else {
                (entry.ns, "")
            };
            world.set_block_state(pos, state, FLAGS).await;
            if !nbt.is_empty() {
                let _ = world.set_block_entity_nbt(pos, &unhex(nbt));
            }
        }
        {
            let mut state = shared.state();
            for entry in &batch {
                if rollback {
                    state.rolled.insert(entry.i);
                } else {
                    state.rolled.remove(&entry.i);
                }
            }
            state.dirty_rolled = true;
        }
        let finished = done + batch.len();
        if rest.is_empty() {
            shared.flush();
            let text = format!(
                "{} finished: {finished} of {total} blocks changed.",
                if rollback { "Rollback" } else { "Restore" }
            );
            tell(&server, sender.as_deref(), &text).await;
            info!("{text}");
        } else {
            apply_batch(shared, rest, rollback, finished, sender);
        }
    });
}

async fn tell(server: &Server, uuid: Option<&str>, text: &str) {
    match uuid
        .and_then(parse_uuid)
        .and_then(|id| server.get_player_by_uuid(id))
    {
        Some(player) => player.send_system_message(msg(text), false),
        None => {
            server
                .broadcast_message(msg(text), TextComponent::text("Server"))
                .await;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

const SUBCOMMANDS: [&str; 10] = [
    "inspect",
    "lookup",
    "rollback",
    "restore",
    "chunk",
    "player",
    "snapshots",
    "snapshot",
    "purge",
    "status",
];
const OPTION_KEYS: [&str; 5] = ["u:", "t:", "r:", "a:", "b:"];
const ACTIONS: [&str; 7] = [
    "break",
    "place",
    "explode",
    "burn",
    "container",
    "take",
    "put",
];

struct AdminSuggestions(Arc<Shared>);

impl CommandSuggestionHandler for AdminSuggestions {
    async fn suggest(
        &self,
        _sender: CommandSender,
        server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let input = request.input.as_str();
        let token_start = input.rfind(' ').map_or(0, |index| index + 1);
        let token = &input[token_start..];
        let words: Vec<&str> = input[..token_start].split_whitespace().skip(1).collect();
        let players = || -> Vec<String> {
            let mut names: Vec<String> = server
                .get_all_players()
                .iter()
                .map(Player::get_name)
                .collect();
            names.extend(
                self.0
                    .state()
                    .players
                    .values()
                    .map(|record| record.name.clone()),
            );
            names.sort_unstable();
            names.dedup();
            names
        };
        // (start inside the token, candidates)
        let (offset, values): (usize, Vec<String>) = match words.first().copied() {
            None => (0, SUBCOMMANDS.iter().map(|v| (*v).to_string()).collect()),
            Some("lookup" | "rollback" | "restore" | "purge" | "l" | "rb" | "rs") => {
                match token.split_once(':') {
                    None => (0, OPTION_KEYS.iter().map(|v| (*v).to_string()).collect()),
                    Some((key, _)) => {
                        let offset = key.len() + 1;
                        let values: Vec<String> = match key {
                            "u" | "user" => players(),
                            "t" | "time" => ["30m", "1h", "6h", "12h", "1d", "3d", "7d", "30d"]
                                .map(String::from)
                                .to_vec(),
                            "r" | "radius" => ["5", "10", "20", "50", "100", "global"]
                                .map(String::from)
                                .to_vec(),
                            "a" | "action" => ACTIONS.map(String::from).to_vec(),
                            _ => Vec::new(),
                        };
                        (offset, values)
                    }
                }
            }
            Some("player" | "snapshots" | "p" | "snaps") if words.len() == 1 => (0, players()),
            Some("snapshot") => match words.len() {
                1 => (0, vec!["restore".to_string()]),
                2 => (0, players()),
                _ => (0, Vec::new()),
            },
            _ => (0, Vec::new()),
        };
        let typed = token[offset..].to_lowercase();
        CommandSuggestions {
            start: (token_start + offset) as u32,
            length: (token.len() - offset) as u32,
            values: values
                .into_iter()
                .filter(|value| value.to_lowercase().starts_with(&typed))
                .map(|value| CommandSuggestion {
                    value,
                    tooltip: None,
                })
                .collect(),
        }
    }
}

struct AdminCommand(Arc<Shared>);

fn help(sender: &CommandSender) {
    for line in [
        "/co inspect - toggle inspector (click any block, chest or anvil for its full history)",
        "/co lookup u:<name> t:<1h> r:<n|global> a:<break|place|explode|burn|container> b:<block>",
        "/co rollback <same options> - undo changes (newest first)",
        "/co restore <same options> - redo rolled back changes",
        "/co chunk - changes per player in the chunk you stand in",
        "/co player <name> - player data, /co snapshots <name>",
        "/co snapshot restore <name> <number> - put a saved inventory back",
        "/co purge t:<30d> - delete log files older than that",
        "/co status, /invsee <name>, /endersee <name>",
    ] {
        say(sender, line);
    }
}

impl CommandHandler for AdminCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        if !has_node(&sender, "use") {
            return Err(CommandError::PermissionDenied);
        }
        let line = match args.get_value("args") {
            Arg::Simple(value) | Arg::Msg(value) => value,
            _ => String::new(),
        };
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some((&sub, rest)) = tokens.split_first() else {
            help(&sender);
            return Ok(1);
        };
        let shared = &self.0;
        match sub {
            "inspect" | "i" => {
                let Some(player) = sender.as_player() else {
                    return Err(CommandError::CommandFailed(msg("Only players can inspect")));
                };
                let uuid = player.get_id().to_string();
                let mut state = shared.state();
                if state.inspecting.remove(&uuid) {
                    say(&sender, "Inspector off.");
                } else {
                    state.inspecting.insert(uuid);
                    say(
                        &sender,
                        "Inspector on: left click a block to see its history, nothing breaks.",
                    );
                }
            }
            "lookup" | "l" => {
                let filter = parse_filter(rest)
                    .await
                    .map_err(|e| CommandError::CommandFailed(msg(e)))?;
                let origin = origin(&sender);
                let since = if filter.time == 0 {
                    0
                } else {
                    now_secs().saturating_sub(filter.time)
                };
                let rolled = shared.state().rolled.clone();
                let mut rows = Vec::new();
                let mut count = 0usize;
                shared.scan(since, |entry| {
                    if matches(&filter, origin.as_ref(), entry) {
                        count += 1;
                        if rows.len() < 15 {
                            rows.push(describe(entry, rolled.contains(&entry.i)));
                        }
                    }
                    count < 100_000
                });
                for row in rows {
                    say(&sender, row);
                }
                say(
                    &sender,
                    format!(
                        "{count} matching changes{}",
                        if count >= 100_000 {
                            " (stopped counting)"
                        } else {
                            ""
                        }
                    ),
                );
            }
            "rollback" | "rb" | "restore" | "rs" => {
                if !has_node(&sender, "rollback") {
                    return Err(CommandError::PermissionDenied);
                }
                let rollback = matches!(sub, "rollback" | "rb");
                let filter = parse_filter(rest)
                    .await
                    .map_err(|e| CommandError::CommandFailed(msg(e)))?;
                if filter.time == 0 || (filter.radius.is_none() && !filter.all_worlds) {
                    return Err(CommandError::CommandFailed(msg(
                        "Give a time (t:1h) and a radius (r:20 or r:global)",
                    )));
                }
                let origin = origin(&sender);
                let since = now_secs().saturating_sub(filter.time);
                let rolled = shared.state().rolled.clone();
                let mut todo = Vec::new();
                shared.scan(since, |entry| {
                    if is_block_entry(entry)
                        && matches(&filter, origin.as_ref(), entry)
                        && rolled.contains(&entry.i) != rollback
                    {
                        todo.push(entry.clone());
                    }
                    todo.len() < MAX_ROLLBACK
                });
                if !rollback {
                    todo.reverse(); // oldest first
                }
                if todo.is_empty() {
                    say(&sender, "Nothing to do.");
                    return Ok(0);
                }
                say(
                    &sender,
                    format!(
                        "{} {} blocks...",
                        if rollback {
                            "Rolling back"
                        } else {
                            "Restoring"
                        },
                        todo.len()
                    ),
                );
                let who = sender.as_player().map(|player| player.get_id().to_string());
                apply_batch(Arc::clone(shared), todo, rollback, 0, who);
            }
            "chunk" => {
                let Some(origin) = origin(&sender) else {
                    return Err(CommandError::CommandFailed(msg(
                        "Only players can use this",
                    )));
                };
                let (cx, cz) = (origin.x.div_euclid(16), origin.z.div_euclid(16));
                let mut per_player: HashMap<String, (u32, u32)> = HashMap::new();
                shared.scan(0, |entry| {
                    if entry.w == origin.world
                        && entry.d == origin.dim
                        && entry.x.div_euclid(16) == cx
                        && entry.z.div_euclid(16) == cz
                    {
                        let slot = per_player.entry(entry.p.clone()).or_default();
                        if entry.a == "p" {
                            slot.1 += 1;
                        } else {
                            slot.0 += 1;
                        }
                    }
                    true
                });
                say(
                    &sender,
                    format!("Chunk {cx} {cz}: {} players changed it", per_player.len()),
                );
                let mut sorted: Vec<_> = per_player.into_iter().collect();
                sorted.sort_by_key(|(_, (b, p))| std::cmp::Reverse(b + p));
                for (name, (broken, placed)) in sorted.into_iter().take(15) {
                    say(
                        &sender,
                        format!("{name}: {broken} broken or taken, {placed} placed"),
                    );
                }
            }
            "player" | "p" => {
                let Some(&name) = rest.first() else {
                    return Err(CommandError::CommandFailed(msg("/co player <name>")));
                };
                show_player(shared, &server, &sender, name);
            }
            "snapshots" | "snaps" => {
                let Some(&name) = rest.first() else {
                    return Err(CommandError::CommandFailed(msg("/co snapshots <name>")));
                };
                let Some(uuid) = resolve_uuid(shared, &server, name) else {
                    return Err(CommandError::CommandFailed(msg("Unknown player")));
                };
                let list = load_snapshots(shared, &uuid);
                if list.is_empty() {
                    say(&sender, "No snapshots.");
                }
                for (index, snap) in list.iter().enumerate() {
                    let items = snap.inv.iter().flatten().count();
                    say(
                        &sender,
                        format!(
                            "#{index} {} ago, {}, {} items in inventory, {} in ender chest, at {} {} {} {}",
                            ago(snap.t),
                            snap.reason,
                            items,
                            snap.ender.iter().flatten().count(),
                            snap.world,
                            snap.pos[0],
                            snap.pos[1],
                            snap.pos[2]
                        ),
                    );
                }
            }
            "snapshot" => {
                if let ["restore", name, number] = rest {
                    if !has_node(&sender, "invsee") {
                        return Err(CommandError::PermissionDenied);
                    }
                    let Some(uuid) = resolve_uuid(shared, &server, name) else {
                        return Err(CommandError::CommandFailed(msg("Unknown player")));
                    };
                    let list = load_snapshots(shared, &uuid);
                    let Some(snap) = number.parse::<usize>().ok().and_then(|n| list.get(n)) else {
                        return Err(CommandError::CommandFailed(msg("No such snapshot")));
                    };
                    snapshot_target(shared, &server, &uuid, "before restore").await;
                    let inv: Items = restore_items(&snap.inv).await;
                    let ender: Items = restore_items(&snap.ender).await;
                    let mut stored = store_inventory(&server, &uuid, inv).await;
                    if stored.is_ok() {
                        stored = store_ender(&server, &uuid, ender).await;
                    }
                    if let Err(error) = stored {
                        return Err(CommandError::CommandFailed(msg(format!(
                            "Could not restore: {error}"
                        ))));
                    }
                    say(&sender, "Inventory and ender chest restored.");
                } else {
                    say(&sender, "/co snapshot restore <name> <number>");
                }
            }
            "purge" => {
                if !has_node(&sender, "rollback") {
                    return Err(CommandError::PermissionDenied);
                }
                let filter = parse_filter(rest)
                    .await
                    .map_err(|e| CommandError::CommandFailed(msg(e)))?;
                if filter.time < 86_400 {
                    return Err(CommandError::CommandFailed(msg("Give at least t:1d")));
                }
                let cutoff = now_secs().saturating_sub(filter.time) / WEEK;
                let mut removed = 0;
                for file in fs::read_dir(&shared.data_dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    let name = file.file_name().into_string().unwrap_or_default();
                    if let Some(week) = name
                        .strip_prefix("log-")
                        .and_then(|n| n.strip_suffix(".jsonl"))
                        .and_then(|n| n.parse::<u64>().ok())
                        && week < cutoff
                        && fs::remove_file(file.path()).is_ok()
                    {
                        removed += 1;
                    }
                }
                say(&sender, format!("Removed {removed} log files."));
            }
            "status" => {
                let mut bytes = 0;
                let mut files = 0;
                for file in fs::read_dir(&shared.data_dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    if file.file_name().to_string_lossy().starts_with("log-") {
                        files += 1;
                        bytes += file.metadata().map_or(0, |meta| meta.len());
                    }
                }
                let state = shared.state();
                say(
                    &sender,
                    format!(
                        "Log: {files} files, {:.1} MB on disk, {} waiting to be written, {} rolled back, {} players known, {} inspecting",
                        bytes as f64 / 1_048_576.0,
                        state.buffer.len(),
                        state.rolled.len(),
                        state.players.len(),
                        state.inspecting.len()
                    ),
                );
            }
            _ => help(&sender),
        }
        Ok(1)
    }
}

fn resolve_uuid(shared: &Shared, server: &Server, name: &str) -> Option<String> {
    if let Some(player) = server.get_player_by_name(name) {
        return Some(player.get_id().to_string());
    }
    shared
        .state()
        .players
        .iter()
        .find(|(_, record)| record.name.eq_ignore_ascii_case(name))
        .map(|(uuid, _)| uuid.clone())
}

fn show_player(shared: &Shared, server: &Server, sender: &CommandSender, name: &str) {
    let online = server.get_player_by_name(name);
    let Some(uuid) = resolve_uuid(shared, server, name) else {
        say(sender, "Unknown player");
        return;
    };
    let record = shared
        .state()
        .players
        .get(&uuid)
        .cloned()
        .unwrap_or_default();
    say(sender, format!("{} ({uuid})", record.name));
    say(
        sender,
        format!(
            "First seen {} ago, last seen {} ago, {} joins",
            ago(record.first_seen),
            ago(record.last_seen),
            record.joins
        ),
    );
    say(
        sender,
        format!(
            "Last place: {} {} {} {}, ip {}",
            record.world, record.pos[0], record.pos[1], record.pos[2], record.ip
        ),
    );
    if let Some(player) = online {
        let (x, y, z) = player.get_position();
        say(
            sender,
            format!(
                "ONLINE in {} at {:.0} {:.0} {:.0}, health {:.1}, food {}, level {}, ping {} ms",
                player.get_world().get_name(),
                x,
                y,
                z,
                player.get_health(),
                player.get_food_level(),
                player.get_experience_level(),
                player.get_ping()
            ),
        );
    }
    say(
        sender,
        format!("{} snapshots saved", load_snapshots(shared, &uuid).len()),
    );
}

// ---------------------------------------------------------------------------------------------
// Inventory and ender chest UI
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Inventory,
    Ender,
}

struct Ui {
    inv: pumpkin_plugin_api::inventory::Inventory,
    target: String,
    kind: Kind,
    confirm_wipe: Cell<bool>,
}

thread_local! {
    static UIS: RefCell<HashMap<String, Rc<Ui>>> = RefCell::new(HashMap::new());
}

type Items = Vec<Option<ItemStack>>;

const INV_SIZE: u32 = 54;
const SLOT_WIPE: u32 = 53;
const SLOT_REFRESH: u32 = 52;
const ENDER_WIPE: u32 = 35;
/// GUI row 4: helmet, chest plate, leggings, boots, offhand.
const GUI_ARMOR: [u32; 5] = [36, 37, 38, 39, 40];
/// Matching indexes in the 41 slot inventory list.
const ARMOR_SLOTS: [usize; 5] = [39, 38, 37, 36, 40];

async fn pane(name: &str) -> ItemStack {
    let stack = ItemStack::new("minecraft:gray_stained_glass_pane", 1);
    stack.set_custom_name(Some(msg(name))).await;
    stack
}

async fn button(item: &str, name: &str) -> ItemStack {
    let stack = ItemStack::new(item, 1);
    stack.set_custom_name(Some(msg(name))).await;
    stack
}

fn gui_to_inv(slot: u32) -> Option<u32> {
    match slot {
        0..=26 => Some(slot + 9),
        27..=35 => Some(slot - 27),
        _ => None,
    }
}

async fn clone_stack(stack: &ItemStack) -> ItemStack {
    let fresh = ItemStack::new(&item_id(stack).await, stack.get_count().await);
    for value in stack.get_components().await {
        if component_name(value.component).is_some() {
            fresh.set_component(value.component, value.value).await;
        }
    }
    fresh
}

fn pad(mut items: Items, size: usize) -> Items {
    items.resize_with(size, || None);
    items
}

/// Inventory of an online player, or the saved one of an offline player.
fn target_inventory(server: &Server, id: &str) -> Option<Items> {
    if let Some(player) = parse_uuid(id).and_then(|uuid| server.get_player_by_uuid(uuid)) {
        return Some(read_inventory(&player));
    }
    server
        .get_offline_inventory(parse_uuid(id)?)
        .map(|items| pad(items, 41))
}

fn target_ender(server: &Server, id: &str) -> Option<Items> {
    if let Some(player) = parse_uuid(id).and_then(|uuid| server.get_player_by_uuid(uuid)) {
        return Some(read_ender(&player));
    }
    server
        .get_offline_ender_chest(parse_uuid(id)?)
        .map(|items| pad(items, 27))
}

async fn store_inventory(server: &Server, id: &str, items: Items) -> Result<(), String> {
    if let Some(player) = parse_uuid(id).and_then(|uuid| server.get_player_by_uuid(uuid)) {
        write_inventory(&player, items).await;
        return Ok(());
    }
    server.set_offline_inventory(parse_uuid(id).ok_or("bad uuid")?, items)
}

async fn store_ender(server: &Server, id: &str, items: Items) -> Result<(), String> {
    if let Some(player) = parse_uuid(id).and_then(|uuid| server.get_player_by_uuid(uuid)) {
        for (slot, item) in items.into_iter().enumerate().take(27) {
            player.set_ender_chest_item(slot as u8, item).await;
        }
        return Ok(());
    }
    server.set_offline_ender_chest(parse_uuid(id).ok_or("bad uuid")?, items)
}

async fn clone_slot(items: &Items, slot: usize) -> Option<ItemStack> {
    match items.get(slot)?.as_ref() {
        Some(stack) => Some(clone_stack(stack).await),
        None => None,
    }
}

async fn fill_ui(ui: &Ui, items: &Items) {
    let inv = &ui.inv;
    match ui.kind {
        Kind::Inventory => {
            for slot in 0..INV_SIZE {
                inv.set_item(slot, None).await;
            }
            for slot in 0..36 {
                if let Some(inv_slot) = gui_to_inv(slot) {
                    inv.set_item(slot, clone_slot(items, inv_slot as usize).await)
                        .await;
                }
            }
            for (gui_slot, item_slot) in GUI_ARMOR.iter().zip(ARMOR_SLOTS) {
                inv.set_item(*gui_slot, clone_slot(items, item_slot).await)
                    .await;
            }
            for slot in 41..INV_SIZE {
                inv.set_item(slot, Some(pane(" ").await)).await;
            }
            inv.set_item(
                SLOT_REFRESH,
                Some(button("minecraft:clock", "Refresh from the player").await),
            )
            .await;
            inv.set_item(
                SLOT_WIPE,
                Some(if ui.confirm_wipe.get() {
                    button("minecraft:tnt", "CLICK AGAIN: wipe the whole inventory").await
                } else {
                    button("minecraft:barrier", "Wipe inventory (a snapshot is saved)").await
                }),
            )
            .await;
        }
        Kind::Ender => {
            for slot in 0..36 {
                inv.set_item(slot, None).await;
            }
            for slot in 0..items.len().min(27) {
                inv.set_item(slot as u32, clone_slot(items, slot).await)
                    .await;
            }
            for slot in 27..36 {
                inv.set_item(slot, Some(pane(" ").await)).await;
            }
            inv.set_item(
                ENDER_WIPE - 1,
                Some(button("minecraft:clock", "Refresh from the player").await),
            )
            .await;
            inv.set_item(
                ENDER_WIPE,
                Some(if ui.confirm_wipe.get() {
                    button("minecraft:tnt", "CLICK AGAIN: wipe the ender chest").await
                } else {
                    button(
                        "minecraft:barrier",
                        "Wipe ender chest (a snapshot is saved)",
                    )
                    .await
                }),
            )
            .await;
        }
    }
}

fn load_ui(server: &Server, ui: &Ui) -> Option<Items> {
    match ui.kind {
        Kind::Inventory => target_inventory(server, &ui.target),
        Kind::Ender => target_ender(server, &ui.target),
    }
}

/// Writes what the admin sees back to the player, online or from the save file.
async fn sync_to_target(server: &Server, ui: &Ui) {
    let Some(mut items) = load_ui(server, ui) else {
        return;
    };
    let inv = &ui.inv;
    let result = match ui.kind {
        Kind::Inventory => {
            for slot in 0..36 {
                if let Some(inv_slot) = gui_to_inv(slot) {
                    items[inv_slot as usize] = inv.get_item(slot);
                }
            }
            for (gui_slot, item_slot) in GUI_ARMOR.iter().zip(ARMOR_SLOTS) {
                items[item_slot] = inv.get_item(*gui_slot);
            }
            store_inventory(server, &ui.target, items).await
        }
        Kind::Ender => {
            for slot in 0..27u32 {
                items[slot as usize] = inv.get_item(slot);
            }
            store_ender(server, &ui.target, items).await
        }
    };
    if let Err(error) = result {
        warn!(%error, "Could not store the inspected inventory");
    }
}

async fn open_ui(
    server: &Server,
    viewer: &Player,
    target: &str,
    target_name: &str,
    kind: Kind,
) -> bool {
    let (screen, title) = match kind {
        Kind::Inventory => (Screen::Generic9x6, format!("{target_name} - inventory")),
        Kind::Ender => (Screen::Generic9x4, format!("{target_name} - ender chest")),
    };
    let gui = Gui::new(screen, msg(title));
    gui.set_allow_grab_items(true).await;
    gui.set_allow_put_items(true).await;
    let ui = Ui {
        inv: gui.get_inventory().await,
        target: target.to_string(),
        kind,
        confirm_wipe: Cell::new(false),
    };
    let Some(items) = load_ui(server, &ui) else {
        return false;
    };
    fill_ui(&ui, &items).await;
    viewer.open_gui(gui).await;
    UIS.with(|uis| {
        uis.borrow_mut()
            .insert(viewer.get_id().to_string(), Rc::new(ui))
    });
    true
}

struct ViewCommand(Arc<Shared>, Kind);

impl CommandHandler for ViewCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        if !has_node(&sender, "invsee") {
            return Err(CommandError::PermissionDenied);
        }
        let Some(viewer) = sender.as_player() else {
            return Err(CommandError::CommandFailed(msg(
                "Only players can use this",
            )));
        };
        let name = match args.get_value("player") {
            Arg::Simple(value) => value,
            _ => String::new(),
        };
        let Some(uuid) = resolve_uuid(&self.0, &server, &name) else {
            return Err(CommandError::CommandFailed(msg("Unknown player")));
        };
        let display = server.get_player_by_name(&name).map_or_else(
            || {
                self.0
                    .state()
                    .players
                    .get(&uuid)
                    .map(|r| r.name.clone())
                    .unwrap_or(name)
            },
            |p| p.get_name(),
        );
        if !open_ui(&server, &viewer, &uuid, &display, self.1).await {
            return Err(CommandError::CommandFailed(msg(
                "This player has no saved data",
            )));
        }
        Ok(1)
    }
}

struct ClickHandler(Arc<Shared>);

impl EventHandler<InventoryClickEvent> for ClickHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryClickEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let viewer = event.player.get_id().to_string();
        let kind = UIS.with(|uis| uis.borrow().get(&viewer).map(|ui| ui.kind));
        let Some(kind) = kind else {
            log_container_click(&self.0, &event).await;
            return;
        };
        let size = if kind == Kind::Inventory {
            INV_SIZE
        } else {
            36
        };
        let Ok(raw) = u32::try_from(event.raw_slot) else {
            return;
        };
        if raw >= size {
            return;
        }
        let (wipe, refresh) = if kind == Kind::Inventory {
            (SLOT_WIPE, SLOT_REFRESH)
        } else {
            (ENDER_WIPE, ENDER_WIPE - 1)
        };
        let locked = raw == wipe
            || raw == refresh
            || (kind == Kind::Inventory && raw >= 41)
            || (kind == Kind::Ender && raw >= 27);
        if locked {
            event.cancelled = true;
            let shared = Arc::clone(&self.0);
            schedule_delayed_task(1, move |server| async move {
                handle_button(&shared, &server, &viewer, raw, wipe, refresh).await;
            });
        } else {
            schedule_delayed_task(1, move |server| async move {
                sync_viewer(&server, &viewer).await;
            });
        }
        let _ = event_ref.set(event);
    }
}

async fn sync_viewer(server: &Server, viewer: &str) {
    if let Some(ui) = open_view(viewer) {
        sync_to_target(server, &ui).await;
    }
}

fn open_view(viewer: &str) -> Option<Rc<Ui>> {
    UIS.with(|uis| uis.borrow().get(viewer).cloned())
}

async fn handle_button(
    shared: &Shared,
    server: &Server,
    viewer: &str,
    raw: u32,
    wipe: u32,
    refresh: u32,
) {
    let Some(ui) = open_view(viewer) else {
        return;
    };
    if raw == refresh {
        ui.confirm_wipe.set(false);
    } else if raw == wipe {
        if ui.confirm_wipe.get() {
            snapshot_target(shared, server, &ui.target, "before wipe").await;
            let _ = match ui.kind {
                Kind::Inventory => {
                    store_inventory(server, &ui.target, (0..41).map(|_| None).collect()).await
                }
                Kind::Ender => {
                    store_ender(server, &ui.target, (0..27).map(|_| None).collect()).await
                }
            };
            ui.confirm_wipe.set(false);
            if let Some(admin) = parse_uuid(viewer).and_then(|id| server.get_player_by_uuid(id)) {
                admin.send_system_message(
                    msg("Wiped. Undo with /co snapshot restore <name> <number>"),
                    false,
                );
            }
        } else {
            ui.confirm_wipe.set(true);
        }
    } else {
        return;
    }
    if let Some(items) = load_ui(server, &ui) {
        fill_ui(&ui, &items).await;
    }
}

struct CloseHandler(Arc<Shared>);

impl EventHandler<InventoryCloseEvent> for CloseHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryCloseEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let viewer = event.player.get_id().to_string();
        if UIS.with(|uis| uis.borrow().contains_key(&viewer)) {
            schedule_delayed_task(1, move |server| async move {
                sync_viewer(&server, &viewer).await;
                UIS.with(|uis| uis.borrow_mut().remove(&viewer));
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Player records
// ---------------------------------------------------------------------------------------------

/// `urgent` records are written with the next flush, the rest at most every [`SEEN_SECS`].
fn touch_player(shared: &Shared, player: &Player, joined: bool, urgent: bool) {
    let (x, y, z) = player.get_position();
    let uuid = player.get_id().to_string();
    let mut state = shared.state();
    let record = state.players.entry(uuid).or_default();
    if record.first_seen == 0 {
        record.first_seen = now_secs();
    }
    let (name, world, ip) = (
        player.get_name(),
        player.get_world().get_name(),
        player.get_ip(),
    );
    let changed = urgent || record.name != name || record.world != world || record.ip != ip;
    record.name = name;
    record.last_seen = now_secs();
    record.world = world;
    record.pos = [x as i32, y as i32, z as i32];
    record.ip = ip;
    if joined {
        record.joins += 1;
    }
    state.dirty_players |= changed;
    state.players_seen = true;
}

struct JoinHandler(Arc<Shared>);

impl EventHandler<PlayerJoinEvent> for JoinHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerJoinEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        touch_player(&self.0, &event.player, true, true);
        snapshot(&self.0, &event.player, "join").await;
    }
}

struct LeaveHandler(Arc<Shared>);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        touch_player(&self.0, &event.player, false, true);
        snapshot(&self.0, &event.player, "quit").await;
        self.0
            .state()
            .inspecting
            .remove(&event.player.get_id().to_string());
    }
}

struct DeathHandler(Arc<Shared>);

impl EventHandler<PlayerDeathEvent> for DeathHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerDeathEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        snapshot(&self.0, &event.player, "death").await;
    }
}

struct TickHandler(Arc<Shared>);

impl EventHandler<ServerTickEndEvent> for TickHandler {
    async fn handle(&self, _server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        let due = {
            let mut state = self.0.state();
            state.ticks += 1;
            if state.ticks >= FLUSH_TICKS {
                state.ticks = 0;
                true
            } else {
                false
            }
        };
        if due {
            // The tick waits for this handler, but not for a task.
            let shared = Arc::clone(&self.0);
            schedule_delayed_task(1, move |server| async move {
                for player in server.get_all_players() {
                    touch_player(&shared, &player, false, false);
                }
                shared.flush();
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------------------------

fn register_permission(context: &Context, node: &str, description: &str) {
    let permission = permission::Permission {
        node: format!("{PLUGIN_NAME}:{node}"),
        description: description.into(),
        default: permission::PermissionDefault::Op(PermissionLevel::Three),
        children: vec![],
    };
    if let Err(error) = context.register_permission(&permission) {
        warn!(%error, node, "Could not register a permission");
    }
}

struct AdminPlugin;

impl Plugin for AdminPlugin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "admin".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "Block history, rollback, inventory inspection and player data".into(),
            dependencies: vec![],
            permissions: vec![
                pumpkin_plugin_api::permissions::FS_READ_DATA.into(),
                pumpkin_plugin_api::permissions::FS_WRITE_DATA.into(),
            ],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let data_dir = PathBuf::from(context.get_data_folder());
        let _ = fs::create_dir_all(data_dir.join("snapshots"));
        let rolled: HashSet<u64> = fs::read_to_string(data_dir.join("rolled.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<u64>>(&text).ok())
            .map(|list| list.into_iter().collect())
            .unwrap_or_default();
        let players = fs::read_to_string(data_dir.join("players.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                rolled,
                players,
                ..State::default()
            }),
            data_dir,
            last_id: AtomicU64::new(0),
        });
        let _ = SHARED.set(Arc::clone(&shared));
        register_permission(
            &context,
            "use",
            "Look up history, inspect and see player data",
        );
        register_permission(
            &context,
            "rollback",
            "Roll back, restore and purge the block log",
        );
        register_permission(
            &context,
            "invsee",
            "See and edit inventories and ender chests, restore snapshots",
        );

        let greedy = CommandNode::argument(
            "args",
            &pumpkin_plugin_api::command::ArgumentType::String(
                pumpkin_plugin_api::command::StringType::Greedy,
            ),
        )
        .suggest(AdminSuggestions(Arc::clone(&shared)));
        let command = Command::new(&["co".to_string(), "admin".to_string()], "Admin toolkit")
            .execute(AdminCommand(Arc::clone(&shared)))
            .then(greedy.execute(AdminCommand(Arc::clone(&shared))));
        context
            .register_command(command, format!("{PLUGIN_NAME}:use"))
            .await;

        for (name, kind) in [("invsee", Kind::Inventory), ("endersee", Kind::Ender)] {
            let player = CommandNode::argument(
                "player",
                &pumpkin_plugin_api::command::ArgumentType::String(
                    pumpkin_plugin_api::command::StringType::SingleWord,
                ),
            )
            .execute(ViewCommand(Arc::clone(&shared), kind));
            let command = Command::new(&[name.to_string()], "Inspect a player").then(player);
            context
                .register_command(command, format!("{PLUGIN_NAME}:use"))
                .await;
        }

        macro_rules! handler {
            ($handler:expr, $priority:expr, $blocking:expr) => {
                context.register_event_handler($handler, $priority, $blocking);
            };
        }
        handler!(
            BreakHandler(Arc::clone(&shared)),
            EventPriority::Lowest,
            true
        );
        handler!(
            PlaceHandler(Arc::clone(&shared)),
            EventPriority::Lowest,
            true
        );
        handler!(
            BurnHandler(Arc::clone(&shared)),
            EventPriority::Lowest,
            true
        );
        handler!(
            ExplodeHandler(Arc::clone(&shared)),
            EventPriority::Lowest,
            true
        );
        handler!(
            InteractHandler(Arc::clone(&shared)),
            EventPriority::High,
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
            JoinHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true
        );
        handler!(
            LeaveHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true
        );
        handler!(
            DeathHandler(Arc::clone(&shared)),
            EventPriority::Lowest,
            true
        );
        handler!(
            TickHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false
        );
        info!("Admin tools ready");
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        if let Some(shared) = SHARED.get() {
            write_snapshots(shared);
            {
                let mut state = shared.state();
                state.dirty_players |= state.players_seen;
            }
            shared.flush();
        }
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(AdminPlugin);
