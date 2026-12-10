//! Admin toolkit: block history with rollback (CoreProtect style), inventory and ender chest
//! inspection with wipe buttons, player snapshots and player data.
//!
//! Block changes are appended to `log-<week>.jsonl` in the plugin data folder. A rollback only
//! flips blocks and marks the entries in `rolled.json`, so `restore` can put them back.

mod components;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Screen, Server,
    command::{Arg, Command, CommandError, CommandNode, CommandSender, ConsumedArgs},
    commands::CommandHandler,
    common::BlockPos,
    data_components::DataComponent,
    events::{
        BlockBreakEvent, BlockPlaceEvent, EventData, EventHandler, EventPriority, InteractAction,
        InventoryClickEvent, InventoryCloseEvent, PlayerDeathEvent, PlayerInteractEvent,
        PlayerJoinEvent, PlayerLeaveEvent, ServerTickEndEvent,
    },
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
const MAX_ROLLBACK: usize = 500_000;
const SNAPSHOT_KEEP: usize = 20;
const FLUSH_TICKS: u32 = 100;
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
    ticks: u32,
    dirty_meta: bool,
}

struct Shared {
    state: Mutex<State>,
    data_dir: PathBuf,
    last_id: AtomicU64,
}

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
        let (entries, meta) = {
            let mut state = self.state();
            let entries = std::mem::take(&mut state.buffer);
            let meta = if state.dirty_meta {
                state.dirty_meta = false;
                Some((
                    serde_json::to_string(&state.rolled.iter().collect::<Vec<_>>()),
                    serde_json::to_string(&state.players),
                ))
            } else {
                None
            };
            (entries, meta)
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
        if let Some((Ok(rolled), Ok(players))) = meta {
            let _ = fs::write(self.data_dir.join("rolled.json"), rolled);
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
                name.strip_prefix("log-")?.strip_suffix(".jsonl")?.parse().ok()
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
fn parse_duration(text: &str) -> Option<u64> {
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

fn is_admin(sender: &CommandSender) -> bool {
    sender
        .as_player()
        .is_none_or(|player| player.get_permission_level() >= PermissionLevel::Three)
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

fn item_id(stack: &ItemStack) -> String {
    let key = stack.get_registry_key();
    if key.contains(':') {
        key
    } else {
        format!("minecraft:{key}")
    }
}

fn is_empty(stack: &Option<ItemStack>) -> bool {
    stack
        .as_ref()
        .is_none_or(|stack| stack.get_count() == 0 || item_id(stack) == "minecraft:air")
}

fn store_item(stack: &Option<ItemStack>) -> Option<StoredItem> {
    if is_empty(stack) {
        return None;
    }
    let stack = stack.as_ref()?;
    let components = stack
        .get_components()
        .into_iter()
        .filter_map(|value| component_name(value.component).map(|name| (name.to_string(), value.value)))
        .collect();
    Some(StoredItem {
        id: item_id(stack),
        count: stack.get_count(),
        components,
    })
}

fn restore_item(item: &Option<StoredItem>) -> Option<ItemStack> {
    let item = item.as_ref()?;
    let stack = ItemStack::new(&item.id, item.count);
    for (name, value) in &item.components {
        if let Some(component) = component_by_name(name) {
            stack.set_component(component, value);
        }
    }
    Some(stack)
}

/// Main slots 0..36 then boots, leggings, chest plate, helmet, offhand.
fn read_inventory(player: &Player) -> Vec<Option<ItemStack>> {
    let inventory = player.get_inventory();
    let main = inventory.as_inventory();
    let mut items: Vec<Option<ItemStack>> = (0..MAIN_SLOTS).map(|slot| main.get_item(slot)).collect();
    items.push(inventory.get_boots());
    items.push(inventory.get_leggings());
    items.push(inventory.get_chestplate());
    items.push(inventory.get_helmet());
    items.push(inventory.get_off_hand());
    items
}

fn write_inventory(player: &Player, items: Vec<Option<ItemStack>>) {
    let inventory = player.get_inventory();
    let main = inventory.as_inventory();
    let mut items = items.into_iter();
    for slot in 0..MAIN_SLOTS {
        main.set_item(slot, items.next().flatten());
    }
    inventory.set_boots(items.next().flatten());
    inventory.set_leggings(items.next().flatten());
    inventory.set_chestplate(items.next().flatten());
    inventory.set_helmet(items.next().flatten());
    inventory.set_off_hand(items.next().flatten());
}

fn read_ender(player: &Player) -> Vec<Option<ItemStack>> {
    (0..27u8).map(|slot| player.get_ender_chest_item(slot)).collect()
}

fn snapshot(shared: &Shared, player: &Player, reason: &str) {
    let (x, y, z) = player.get_position();
    let snap = Snapshot {
        t: now_secs(),
        reason: reason.to_string(),
        world: player.get_world().get_name(),
        pos: [x as i32, y as i32, z as i32],
        inv: read_inventory(player).iter().map(store_item).collect(),
        ender: read_ender(player).iter().map(store_item).collect(),
    };
    let path = shared
        .data_dir
        .join("snapshots")
        .join(format!("{}.json", player.get_id()));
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
    fs::read_to_string(shared.data_dir.join("snapshots").join(format!("{uuid}.json")))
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
    fn handle(&self, _server: Server, mut event: EventData<BlockBreakEvent>) -> EventData<BlockBreakEvent> {
        let Some(player) = event.player.as_ref() else {
            return event;
        };
        let uuid = player.get_id().to_string();
        let world = player.get_world();
        let pos = event.block_pos;
        if self.0.state().inspecting.contains(&uuid) {
            event.cancelled = true;
            show_history(&self.0, player, &world, pos);
            return event;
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
        event
    }
}

struct PlaceHandler(Arc<Shared>);

impl EventHandler<BlockPlaceEvent> for PlaceHandler {
    fn handle(&self, _server: Server, mut event: EventData<BlockPlaceEvent>) -> EventData<BlockPlaceEvent> {
        let player = &event.player;
        let uuid = player.get_id().to_string();
        let world = player.get_world();
        let pos = event.block_pos;
        if self.0.state().inspecting.contains(&uuid) {
            event.cancelled = true;
            show_history(&self.0, player, &world, pos);
            return event;
        }
        let before = world.get_block_state_id(pos);
        let before_name = world.get_block(pos).name;
        let shared = Arc::clone(&self.0);
        let name = player.get_name();
        let placed = event.block_placed.clone();
        let slot = Mutex::new(Some((name, uuid, before_name, placed)));
        schedule_delayed_task(1, move |server| {
            let Some((name, uuid, before_name, placed)) = slot.lock().ok().and_then(|mut guard| guard.take()) else {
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
        event
    }
}

struct InteractHandler(Arc<Shared>);

impl EventHandler<PlayerInteractEvent> for InteractHandler {
    fn handle(&self, _server: Server, mut event: EventData<PlayerInteractEvent>) -> EventData<PlayerInteractEvent> {
        if event.action != InteractAction::RightClickBlock && event.action != InteractAction::LeftClickBlock {
            return event;
        }
        let Some(pos) = event.clicked_pos else {
            return event;
        };
        let uuid = event.player.get_id().to_string();
        if self.0.state().inspecting.contains(&uuid) && event.action == InteractAction::LeftClickBlock {
            event.cancelled = true;
            let world = event.player.get_world();
            show_history(&self.0, &event.player, &world, pos);
        }
        event
    }
}

fn show_history(shared: &Shared, player: &Player, world: &World, pos: BlockPos) {
    let (name, dim) = (world.get_name(), world.get_dimension());
    let mut rows = Vec::new();
    let rolled = shared.state().rolled.clone();
    shared.scan(0, |entry| {
        if entry.x == pos.x && entry.y == pos.y && entry.z == pos.z && entry.w == name && entry.d == dim {
            rows.push(entry.clone());
        }
        rows.len() < 8
    });
    player.send_system_message(
        msg(format!("--- {} {} {} ---", pos.x, pos.y, pos.z)),
        false,
    );
    if rows.is_empty() {
        player.send_system_message(msg("No history here."), false);
    }
    for entry in rows {
        player.send_system_message(msg(describe(&entry, rolled.contains(&entry.i))), false);
    }
}

fn describe(entry: &Entry, rolled: bool) -> String {
    let (verb, block) = if entry.a == "b" {
        ("broke", short(&entry.bn))
    } else {
        ("placed", short(&entry.nn))
    };
    format!(
        "{} ago: {} {} {} at {} {} {}{}",
        ago(entry.t),
        entry.p,
        verb,
        block,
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

fn parse_filter(tokens: &[&str]) -> Result<Filter, String> {
    let mut filter = Filter::default();
    for token in tokens {
        let (key, value) = token.split_once(':').ok_or_else(|| format!("Unknown option: {token}"))?;
        match key {
            "u" | "user" => filter.user = Some(value.to_lowercase()),
            "t" | "time" => filter.time = parse_duration(value).ok_or("Bad time, use for example 1h30m")?,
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
        let wanted = match action.as_str() {
            "break" | "b" | "remove" => "b",
            "place" | "p" => "p",
            _ => "",
        };
        if entry.a != wanted {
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

fn apply_batch(shared: Arc<Shared>, mut todo: Vec<Entry>, rollback: bool, done: usize, sender: Option<String>) {
    let total = done + todo.len();
    let take = todo.len().min(BATCH);
    let batch: Vec<Entry> = todo.drain(..take).collect();
    let rest = todo;
    let slot = Mutex::new(Some((shared, rest, sender)));
    schedule_delayed_task(1, move |server| {
        let Some((shared, rest, sender)) = slot.lock().ok().and_then(|mut guard| guard.take()) else {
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
            world.set_block_state(pos, state, FLAGS);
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
            state.dirty_meta = true;
        }
        let finished = done + batch.len();
        if rest.is_empty() {
            shared.flush();
            let text = format!(
                "{} finished: {finished} of {total} blocks changed.",
                if rollback { "Rollback" } else { "Restore" }
            );
            tell(&server, sender.as_deref(), &text);
            info!("{text}");
        } else {
            apply_batch(shared, rest, rollback, finished, sender);
        }
    });
}

fn tell(server: &Server, uuid: Option<&str>, text: &str) {
    match uuid.and_then(parse_uuid).and_then(|id| server.get_player_by_uuid(id)) {
        Some(player) => player.send_system_message(msg(text), false),
        None => server.broadcast(text),
    }
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

struct AdminCommand(Arc<Shared>);

fn help(sender: &CommandSender) {
    for line in [
        "/co inspect - toggle inspector (left click a block)",
        "/co lookup u:<name> t:<1h> r:<n|global> a:<break|place> b:<block>",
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
    fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        if !is_admin(&sender) {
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
                    say(&sender, "Inspector on: left click a block to see its history, nothing breaks.");
                }
            }
            "lookup" | "l" => {
                let filter = parse_filter(rest).map_err(|e| CommandError::CommandFailed(msg(e)))?;
                let origin = origin(&sender);
                let since = if filter.time == 0 { 0 } else { now_secs().saturating_sub(filter.time) };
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
                say(&sender, format!("{count} matching changes{}", if count >= 100_000 { " (stopped counting)" } else { "" }));
            }
            "rollback" | "rb" | "restore" | "rs" => {
                let rollback = matches!(sub, "rollback" | "rb");
                let filter = parse_filter(rest).map_err(|e| CommandError::CommandFailed(msg(e)))?;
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
                    if matches(&filter, origin.as_ref(), entry) && rolled.contains(&entry.i) != rollback {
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
                say(&sender, format!("{} {} blocks...", if rollback { "Rolling back" } else { "Restoring" }, todo.len()));
                let who = sender.as_player().map(|player| player.get_id().to_string());
                apply_batch(Arc::clone(shared), todo, rollback, 0, who);
            }
            "chunk" => {
                let Some(origin) = origin(&sender) else {
                    return Err(CommandError::CommandFailed(msg("Only players can use this")));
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
                        if entry.a == "b" {
                            slot.0 += 1;
                        } else {
                            slot.1 += 1;
                        }
                    }
                    true
                });
                say(&sender, format!("Chunk {cx} {cz}: {} players changed it", per_player.len()));
                let mut sorted: Vec<_> = per_player.into_iter().collect();
                sorted.sort_by_key(|(_, (b, p))| std::cmp::Reverse(b + p));
                for (name, (broken, placed)) in sorted.into_iter().take(15) {
                    say(&sender, format!("{name}: {broken} broken, {placed} placed"));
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
                    let Some(player) = server.get_player_by_name(name) else {
                        return Err(CommandError::CommandFailed(msg("The player has to be online")));
                    };
                    let list = load_snapshots(shared, &player.get_id().to_string());
                    let Some(snap) = number.parse::<usize>().ok().and_then(|n| list.get(n)) else {
                        return Err(CommandError::CommandFailed(msg("No such snapshot")));
                    };
                    snapshot(shared, &player, "before restore");
                    write_inventory(&player, snap.inv.iter().map(restore_item).collect());
                    for (slot, item) in snap.ender.iter().enumerate() {
                        player.set_ender_chest_item(slot as u8, restore_item(item));
                    }
                    say(&sender, "Inventory and ender chest restored.");
                } else {
                    say(&sender, "/co snapshot restore <name> <number>");
                }
            }
            "purge" => {
                let filter = parse_filter(rest).map_err(|e| CommandError::CommandFailed(msg(e)))?;
                if filter.time < 86_400 {
                    return Err(CommandError::CommandFailed(msg("Give at least t:1d")));
                }
                let cutoff = now_secs().saturating_sub(filter.time) / WEEK;
                let mut removed = 0;
                for file in fs::read_dir(&shared.data_dir).into_iter().flatten().flatten() {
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
                for file in fs::read_dir(&shared.data_dir).into_iter().flatten().flatten() {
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
    let record = shared.state().players.get(&uuid).cloned().unwrap_or_default();
    say(sender, format!("{} ({uuid})", record.name));
    say(sender, format!("First seen {} ago, last seen {} ago, {} joins", ago(record.first_seen), ago(record.last_seen), record.joins));
    say(sender, format!("Last place: {} {} {} {}, ip {}", record.world, record.pos[0], record.pos[1], record.pos[2], record.ip));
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
    say(sender, format!("{} snapshots saved", load_snapshots(shared, &uuid).len()));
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
    confirm_wipe: bool,
}

thread_local! {
    static UIS: RefCell<HashMap<String, Ui>> = RefCell::new(HashMap::new());
}

const INV_SIZE: u32 = 54;
const SLOT_WIPE: u32 = 53;
const SLOT_REFRESH: u32 = 52;
const ENDER_WIPE: u32 = 35;
/// GUI rows 0-2 show the main inventory (slots 9..36), row 3 the hotbar, row 4 armor and offhand.
const GUI_ARMOR: [u32; 5] = [36, 37, 38, 39, 40];

fn pane(name: &str) -> ItemStack {
    let stack = ItemStack::new("minecraft:gray_stained_glass_pane", 1);
    stack.set_custom_name(Some(msg(name)));
    stack
}

fn button(item: &str, name: &str) -> ItemStack {
    let stack = ItemStack::new(item, 1);
    stack.set_custom_name(Some(msg(name)));
    stack
}

fn gui_to_inv(slot: u32) -> Option<u32> {
    match slot {
        0..=26 => Some(slot + 9),
        27..=35 => Some(slot - 27),
        _ => None,
    }
}

fn fill_ui(ui: &Ui, target: &Player) {
    let inv = &ui.inv;
    match ui.kind {
        Kind::Inventory => {
            let items = read_inventory(target);
            for slot in 0..INV_SIZE {
                inv.set_item(slot, None);
            }
            for slot in 0..36 {
                if let Some(inv_slot) = gui_to_inv(slot) {
                    inv.set_item(slot, items[inv_slot as usize].as_ref().map(clone_stack));
                }
            }
            // helmet, chest plate, leggings, boots, offhand
            let order = [39usize, 38, 37, 36, 40];
            for (gui_slot, item_slot) in GUI_ARMOR.iter().zip(order) {
                inv.set_item(*gui_slot, items[item_slot].as_ref().map(clone_stack));
            }
            for slot in 41..INV_SIZE {
                inv.set_item(slot, Some(pane(" ")));
            }
            inv.set_item(SLOT_REFRESH, Some(button("minecraft:clock", "Refresh from the player")));
            inv.set_item(
                SLOT_WIPE,
                Some(if ui.confirm_wipe {
                    button("minecraft:tnt", "CLICK AGAIN: wipe the whole inventory")
                } else {
                    button("minecraft:barrier", "Wipe inventory (a snapshot is saved)")
                }),
            );
        }
        Kind::Ender => {
            for slot in 0..36 {
                inv.set_item(slot, None);
            }
            for (slot, item) in read_ender(target).iter().enumerate() {
                inv.set_item(slot as u32, item.as_ref().map(clone_stack));
            }
            for slot in 27..36 {
                inv.set_item(slot, Some(pane(" ")));
            }
            inv.set_item(ENDER_WIPE - 1, Some(button("minecraft:clock", "Refresh from the player")));
            inv.set_item(
                ENDER_WIPE,
                Some(if ui.confirm_wipe {
                    button("minecraft:tnt", "CLICK AGAIN: wipe the ender chest")
                } else {
                    button("minecraft:barrier", "Wipe ender chest (a snapshot is saved)")
                }),
            );
        }
    }
}

fn clone_stack(stack: &ItemStack) -> ItemStack {
    restore_item(&store_item(&Some(ItemStack::new(&item_id(stack), stack.get_count()))))
        .map(|fresh| {
            for value in stack.get_components() {
                if component_name(value.component).is_some() {
                    fresh.set_component(value.component, &value.value);
                }
            }
            fresh
        })
        .unwrap_or_else(|| ItemStack::new("minecraft:air", 0))
}

/// Writes what the admin sees back to the player.
fn sync_to_target(ui: &Ui, target: &Player) {
    let inv = &ui.inv;
    match ui.kind {
        Kind::Inventory => {
            let mut items = read_inventory(target);
            for slot in 0..36 {
                if let Some(inv_slot) = gui_to_inv(slot) {
                    items[inv_slot as usize] = inv.get_item(slot);
                }
            }
            let order = [39usize, 38, 37, 36, 40];
            for (gui_slot, item_slot) in GUI_ARMOR.iter().zip(order) {
                items[item_slot] = inv.get_item(*gui_slot);
            }
            write_inventory(target, items);
        }
        Kind::Ender => {
            for slot in 0..27u32 {
                target.set_ender_chest_item(slot as u8, inv.get_item(slot));
            }
        }
    }
}

fn open_ui(shared: &Shared, viewer: &Player, target: &Player, kind: Kind) {
    let (screen, title) = match kind {
        Kind::Inventory => (Screen::Generic9x6, format!("{} - inventory", target.get_name())),
        Kind::Ender => (Screen::Generic9x4, format!("{} - ender chest", target.get_name())),
    };
    let gui = Gui::new(screen, msg(title));
    gui.set_allow_grab_items(true);
    gui.set_allow_put_items(true);
    let ui = Ui {
        inv: gui.get_inventory(),
        target: target.get_id().to_string(),
        kind,
        confirm_wipe: false,
    };
    fill_ui(&ui, target);
    viewer.open_gui(gui);
    let _ = shared;
    UIS.with(|uis| uis.borrow_mut().insert(viewer.get_id().to_string(), ui));
}

struct ViewCommand(Arc<Shared>, Kind);

impl CommandHandler for ViewCommand {
    fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        if !is_admin(&sender) {
            return Err(CommandError::PermissionDenied);
        }
        let Some(viewer) = sender.as_player() else {
            return Err(CommandError::CommandFailed(msg("Only players can use this")));
        };
        let name = match args.get_value("player") {
            Arg::Simple(value) => value,
            _ => String::new(),
        };
        let Some(target) = server.get_player_by_name(&name) else {
            return Err(CommandError::CommandFailed(msg(
                "That player is not online, use /co snapshots for their last saved inventory",
            )));
        };
        open_ui(&self.0, &viewer, &target, self.1);
        Ok(1)
    }
}

struct ClickHandler(Arc<Shared>);

impl EventHandler<InventoryClickEvent> for ClickHandler {
    fn handle(&self, _server: Server, mut event: EventData<InventoryClickEvent>) -> EventData<InventoryClickEvent> {
        let viewer = event.player.get_id().to_string();
        let kind = UIS.with(|uis| uis.borrow().get(&viewer).map(|ui| ui.kind));
        let Some(kind) = kind else {
            return event;
        };
        let size = if kind == Kind::Inventory { INV_SIZE } else { 36 };
        let Ok(raw) = u32::try_from(event.raw_slot) else {
            return event;
        };
        if raw >= size {
            // Clicks in the admin's own inventory are fine, except shift clicks into the panes.
            return event;
        }
        let (wipe, refresh) = if kind == Kind::Inventory { (SLOT_WIPE, SLOT_REFRESH) } else { (ENDER_WIPE, ENDER_WIPE - 1) };
        let locked = raw == wipe
            || raw == refresh
            || (kind == Kind::Inventory && raw >= 41)
            || (kind == Kind::Ender && raw >= 27);
        if locked {
            event.cancelled = true;
            let shared = Arc::clone(&self.0);
            schedule_delayed_task(1, move |server| handle_button(&shared, &server, &viewer, raw, wipe, refresh));
        } else {
            let shared = Arc::clone(&self.0);
            schedule_delayed_task(1, move |server| sync_viewer(&shared, &server, &viewer));
        }
        event
    }
}

fn sync_viewer(_shared: &Shared, server: &Server, viewer: &str) {
    let Some(target) = UIS.with(|uis| uis.borrow().get(viewer).map(|ui| ui.target.clone())) else {
        return;
    };
    let Some(target) = parse_uuid(&target).and_then(|id| server.get_player_by_uuid(id)) else {
        return;
    };
    UIS.with(|uis| {
        if let Some(ui) = uis.borrow().get(viewer) {
            sync_to_target(ui, &target);
        }
    });
}

fn handle_button(shared: &Shared, server: &Server, viewer: &str, raw: u32, wipe: u32, refresh: u32) {
    let Some(target_id) = UIS.with(|uis| uis.borrow().get(viewer).map(|ui| ui.target.clone())) else {
        return;
    };
    let Some(target) = parse_uuid(&target_id).and_then(|id| server.get_player_by_uuid(id)) else {
        return;
    };
    UIS.with(|uis| {
        let mut uis = uis.borrow_mut();
        let Some(ui) = uis.get_mut(viewer) else {
            return;
        };
        if raw == refresh {
            ui.confirm_wipe = false;
            fill_ui(ui, &target);
        } else if raw == wipe {
            if ui.confirm_wipe {
                snapshot(shared, &target, "before wipe");
                match ui.kind {
                    Kind::Inventory => target.get_inventory().clear_all(),
                    Kind::Ender => target.clear_ender_chest(),
                }
                ui.confirm_wipe = false;
                if let Some(admin) = parse_uuid(viewer).and_then(|id| server.get_player_by_uuid(id)) {
                    admin.send_system_message(
                        msg(format!("Wiped {}. Undo with /co snapshot restore {} <number>", target.get_name(), target.get_name())),
                        false,
                    );
                }
            } else {
                ui.confirm_wipe = true;
            }
            fill_ui(ui, &target);
        }
    });
}

struct CloseHandler(Arc<Shared>);

impl EventHandler<InventoryCloseEvent> for CloseHandler {
    fn handle(&self, _server: Server, event: EventData<InventoryCloseEvent>) -> EventData<InventoryCloseEvent> {
        let viewer = event.player.get_id().to_string();
        if UIS.with(|uis| uis.borrow().contains_key(&viewer)) {
            let shared = Arc::clone(&self.0);
            schedule_delayed_task(1, move |server| {
                // Final sync only when the wipe button did not just empty the player.
                sync_viewer(&shared, &server, &viewer);
                UIS.with(|uis| uis.borrow_mut().remove(&viewer));
            });
        }
        event
    }
}

// ---------------------------------------------------------------------------------------------
// Player records
// ---------------------------------------------------------------------------------------------

fn touch_player(shared: &Shared, player: &Player, joined: bool) {
    let (x, y, z) = player.get_position();
    let uuid = player.get_id().to_string();
    let mut state = shared.state();
    let record = state.players.entry(uuid).or_default();
    if record.first_seen == 0 {
        record.first_seen = now_secs();
    }
    record.name = player.get_name();
    record.last_seen = now_secs();
    record.world = player.get_world().get_name();
    record.pos = [x as i32, y as i32, z as i32];
    record.ip = player.get_ip();
    if joined {
        record.joins += 1;
    }
    state.dirty_meta = true;
}

struct JoinHandler(Arc<Shared>);

impl EventHandler<PlayerJoinEvent> for JoinHandler {
    fn handle(&self, _server: Server, event: EventData<PlayerJoinEvent>) -> EventData<PlayerJoinEvent> {
        touch_player(&self.0, &event.player, true);
        snapshot(&self.0, &event.player, "join");
        event
    }
}

struct LeaveHandler(Arc<Shared>);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    fn handle(&self, _server: Server, event: EventData<PlayerLeaveEvent>) -> EventData<PlayerLeaveEvent> {
        touch_player(&self.0, &event.player, false);
        snapshot(&self.0, &event.player, "quit");
        self.0.state().inspecting.remove(&event.player.get_id().to_string());
        event
    }
}

struct DeathHandler(Arc<Shared>);

impl EventHandler<PlayerDeathEvent> for DeathHandler {
    fn handle(&self, _server: Server, event: EventData<PlayerDeathEvent>) -> EventData<PlayerDeathEvent> {
        snapshot(&self.0, &event.player, "death");
        event
    }
}

struct TickHandler(Arc<Shared>);

impl EventHandler<ServerTickEndEvent> for TickHandler {
    fn handle(&self, server: Server, event: EventData<ServerTickEndEvent>) -> EventData<ServerTickEndEvent> {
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
            for player in server.get_all_players() {
                touch_player(&self.0, &player, false);
            }
            self.0.flush();
        }
        event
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

    fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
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
        register_permission(&context, "use", "Use the admin tools");

        let greedy = CommandNode::argument(
            "args",
            &pumpkin_plugin_api::command::ArgumentType::String(pumpkin_plugin_api::command::StringType::Greedy),
        );
        let command = Command::new(&["co".to_string(), "admin".to_string()], "Admin toolkit")
            .execute(AdminCommand(Arc::clone(&shared)))
            .then(greedy.execute(AdminCommand(Arc::clone(&shared))));
        context.register_command(command, &format!("{PLUGIN_NAME}:use"));

        for (name, kind) in [("invsee", Kind::Inventory), ("endersee", Kind::Ender)] {
            let player = CommandNode::argument(
                "player",
                &pumpkin_plugin_api::command::ArgumentType::String(pumpkin_plugin_api::command::StringType::SingleWord),
            )
            .execute(ViewCommand(Arc::clone(&shared), kind));
            let command = Command::new(&[name.to_string()], "Inspect a player").then(player);
            context.register_command(command, &format!("{PLUGIN_NAME}:use"));
        }

        macro_rules! handler {
            ($handler:expr, $priority:expr, $blocking:expr) => {
                context.register_event_handler($handler, $priority, $blocking)?;
            };
        }
        handler!(BreakHandler(Arc::clone(&shared)), EventPriority::Lowest, true);
        handler!(PlaceHandler(Arc::clone(&shared)), EventPriority::Lowest, true);
        handler!(InteractHandler(Arc::clone(&shared)), EventPriority::High, true);
        handler!(ClickHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(CloseHandler(Arc::clone(&shared)), EventPriority::Normal, false);
        handler!(JoinHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(LeaveHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(DeathHandler(Arc::clone(&shared)), EventPriority::Lowest, true);
        handler!(TickHandler(Arc::clone(&shared)), EventPriority::Normal, false);
        info!("Admin tools ready");
        Ok(())
    }

    fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(AdminPlugin);
