//! Natural leaves go within a few seconds of their tree being cut, without raising the
//! random tick speed. What may go is decided in [`rules`].

mod rules;

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Server,
    common::BlockPos,
    events::{BlockBreakEvent, BlockPlaceEvent, EventHandler, EventPriority, EventRef},
    scheduler::schedule_delayed_task,
    server::CommandSender,
    world::{World, block_state_to_info},
};
use rules::{Cell, Pos};
use tracing::{info, warn};

/// Ticks between the cut and looking at what it left behind, so the log is gone.
const SCAN_DELAY: u64 = 2;
/// Chunks this close to a player are loaded. An unloaded one reads as air, which would
/// hide the log that holds a leaf.
const PLAYER_RANGE: f64 = 64.0;
/// A crown takes between three and seven seconds.
const MIN_SPREAD: u64 = 60;
const MAX_SPREAD: u64 = 140;
const PLACED_FILE: &str = "placed_logs.json";
/// The file holds every placed log and is rewritten whole, so a building spree shares one write.
const SAVE_DELAY: u64 = 100;

/// World name and dimension, to find the same world again later.
type WorldKey = (String, String);

#[derive(Default)]
struct State {
    /// Logs players put down. Cutting one of those is not cutting a tree.
    placed: HashSet<(String, String, Pos)>,
    /// Leaves already waiting for their turn.
    pending: HashSet<(WorldKey, Pos)>,
    save_queued: bool,
    rng: u64,
}

struct Shared {
    file: PathBuf,
    state: Mutex<State>,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn queue_save(self: &Arc<Self>) {
        if std::mem::replace(&mut self.state().save_queued, true) {
            return;
        }
        let shared = Arc::clone(self);
        schedule_delayed_task(SAVE_DELAY, move |_| async move { shared.save() });
    }

    fn save(&self) {
        let json = {
            let mut state = self.state();
            state.save_queued = false;
            serde_json::to_string(&state.placed)
        };
        let temporary = self.file.with_extension("tmp");
        if let Err(error) = json
            .map_err(std::io::Error::from)
            .and_then(|json| fs::write(&temporary, json))
            .and_then(|()| fs::rename(&temporary, &self.file))
        {
            warn!(%error, "Could not store the placed logs");
        }
    }
}

fn random(state: &mut u64) -> u64 {
    // xorshift: only decides in which order leaves fall.
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Block lookups in one world, remembering what each state ID means.
struct Lookup<'a> {
    world: &'a World,
    states: HashMap<u16, Cell>,
    /// Asking the server is the slow part. Removing an unheld leaf never changes whether
    /// another one is held, so answers stay good for as long as the lookup lives.
    seen: HashMap<Pos, Cell>,
}

impl Lookup<'_> {
    fn new(world: &World) -> Lookup<'_> {
        Lookup {
            world,
            states: HashMap::new(),
            seen: HashMap::new(),
        }
    }

    fn property(&self, (x, y, z): Pos, key: &str) -> bool {
        let id = self.world.get_block_state_id(BlockPos { x, y, z });
        block_state_to_info(id).is_some_and(|info| {
            info.properties
                .iter()
                .any(|(name, value)| name == key && value == "true")
        })
    }

    fn cell(&mut self, pos: Pos) -> Cell {
        if let Some(cell) = self.seen.get(&pos) {
            return *cell;
        }
        let (x, y, z) = pos;
        let id = self.world.get_block_state_id(BlockPos { x, y, z });
        let cell = *self.states.entry(id).or_insert_with(|| {
            block_state_to_info(id).map_or(Cell::Other, |info| {
                let persistent = info
                    .properties
                    .iter()
                    .any(|(key, value)| key == "persistent" && value == "true");
                rules::classify(
                    info.name.strip_prefix("minecraft:").unwrap_or(&info.name),
                    persistent,
                )
            })
        });
        self.seen.insert(pos, cell);
        cell
    }
}

/// The command prefix that reaches the world of `key`, if it is one of the server's own
/// three. Leaves are broken through `setblock ... destroy`, which drops their loot, and the
/// console can only aim that at these.
fn command_prefix(server: &Server, (name, dimension): &WorldKey) -> Option<String> {
    let main = server.get_world_by_name("minecraft:overworld")?.get_name();
    (*name == main).then(|| format!("execute in {dimension} run "))
}

fn find_world(server: &Server, (name, dimension): &WorldKey) -> Option<World> {
    server
        .get_all_worlds()
        .into_iter()
        .find(|world| &world.get_name() == name && &world.get_dimension() == dimension)
}

/// Looks at what cutting the log at `cut` left without a trunk and lets it fall bit by bit.
fn scan(shared: &Arc<Shared>, server: &Server, key: &WorldKey, cut: Pos, log: u8) {
    let Some(world) = find_world(server, key) else {
        return;
    };
    let mut lookup = Lookup::new(&world);
    let leaves = rules::decaying(cut, log, &mut |pos| lookup.cell(pos));

    let mut turns: HashMap<u64, Vec<Pos>> = HashMap::new();
    {
        let mut state = shared.state();
        let mut fresh: Vec<Pos> = leaves
            .into_iter()
            .filter(|pos| state.pending.insert((key.clone(), *pos)))
            .collect();
        if fresh.is_empty() {
            return;
        }
        // Roughly from the cut outwards, with enough noise not to look like a wave.
        let mut order: Vec<(u64, Pos)> = fresh
            .drain(..)
            .map(|pos| {
                let distance =
                    (pos.0.abs_diff(cut.0) + pos.1.abs_diff(cut.1) + pos.2.abs_diff(cut.2)) as u64;
                (distance * 10 + random(&mut state.rng) % 60, pos)
            })
            .collect();
        order.sort_unstable();
        let spread = MIN_SPREAD + random(&mut state.rng) % (MAX_SPREAD - MIN_SPREAD + 1);
        let count = order.len() as u64;
        for (index, (_, pos)) in order.into_iter().enumerate() {
            let turn = 1 + index as u64 * (spread - 1) / count.max(1);
            turns.entry(turn).or_default().push(pos);
        }
    }
    for (turn, positions) in turns {
        let shared = Arc::clone(shared);
        let key = key.clone();
        schedule_delayed_task(turn, move |server| async move {
            fall(&shared, &server, &key, &positions, log).await;
        });
    }
}

async fn fall(shared: &Shared, server: &Server, key: &WorldKey, positions: &[Pos], log: u8) {
    {
        let mut state = shared.state();
        for pos in positions {
            state.pending.remove(&(key.clone(), *pos));
        }
    }
    let (Some(world), Some(prefix)) = (find_world(server, key), command_prefix(server, key)) else {
        return;
    };
    let players: Vec<_> = server
        .get_all_players()
        .iter()
        .filter(|player| {
            let other = player.get_world();
            other.get_name() == key.0 && other.get_dimension() == key.1
        })
        .map(|player| player.as_entity().get_position())
        .collect();
    let mut lookup = Lookup::new(&world);
    for &(x, y, z) in positions {
        let loaded = players.iter().any(|at| {
            (at.0 - f64::from(x)).abs() <= PLAYER_RANGE
                && (at.2 - f64::from(z)).abs() <= PLAYER_RANGE
        });
        // Checked again: somebody may have built here, or put a log back, in the meantime.
        if loaded && rules::may_decay((x, y, z), log, &mut |pos| lookup.cell(pos)) {
            // Destroying leaves a waterlogged block's water; setting air would take it.
            let left = if lookup.property((x, y, z), "waterlogged") {
                "water"
            } else {
                "air"
            };
            server
                .execute_command(
                    format!("{prefix}setblock {x} {y} {z} minecraft:{left} destroy"),
                    CommandSender::Console,
                )
                .await;
        }
    }
}

struct BreakHandler(Arc<Shared>);

impl EventHandler<BlockBreakEvent> for BreakHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, BlockBreakEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let name = event
            .block
            .strip_prefix("minecraft:")
            .unwrap_or(&event.block);
        let Cell::Log { species, natural } = rules::classify(name, false) else {
            return;
        };
        let (Some(player), false) = (event.player.as_ref(), event.cancelled) else {
            return;
        };
        let world = player.get_world();
        let key = (world.get_name(), world.get_dimension());
        let cut = (event.block_pos.x, event.block_pos.y, event.block_pos.z);
        let shared = Arc::clone(&self.0);
        schedule_delayed_task(SCAN_DELAY, move |server| async move {
            let Some(world) = find_world(&server, &key) else {
                return;
            };
            // Cancelled by a protection plugin: the log is still there and nothing changed.
            if matches!(Lookup::new(&world).cell(cut), Cell::Log { .. }) {
                return;
            }
            let was_placed = shared
                .state()
                .placed
                .remove(&(key.0.clone(), key.1.clone(), cut));
            if was_placed {
                shared.queue_save();
            } else if natural {
                scan(&shared, &server, &key, cut, species);
            }
        });
    }
}

struct PlaceHandler(Arc<Shared>);

impl EventHandler<BlockPlaceEvent> for PlaceHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, BlockPlaceEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let name = event
            .block_placed
            .strip_prefix("minecraft:")
            .unwrap_or(&event.block_placed);
        if event.cancelled || !matches!(rules::classify(name, false), Cell::Log { .. }) {
            return;
        }
        let world = event.player.get_world();
        let pos = (event.block_pos.x, event.block_pos.y, event.block_pos.z);
        let new = self
            .0
            .state()
            .placed
            .insert((world.get_name(), world.get_dimension(), pos));
        if new {
            self.0.queue_save();
        }
    }
}

struct LeafDecayPlugin;

impl Plugin for LeafDecayPlugin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "pumpkin-leaf-decay".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "Natural leaves decay within seconds after a tree is cut".into(),
            dependencies: vec![],
            permissions: vec![
                pumpkin_plugin_api::permissions::FS_READ_DATA.into(),
                pumpkin_plugin_api::permissions::FS_WRITE_DATA.into(),
            ],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let folder = PathBuf::from(context.get_data_folder());
        let _ = fs::create_dir_all(&folder);
        let file = folder.join(PLACED_FILE);
        let placed = match fs::read_to_string(&file) {
            Ok(json) => serde_json::from_str::<Vec<(String, String, Pos)>>(&json)
                // Starting empty would forget which logs are builds.
                .map_err(|error| format!("unreadable {}: {error}", file.display()))?
                .into_iter()
                .collect(),
            Err(_) => HashSet::new(),
        };
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9E37_79B9_7F4A_7C15, |time| time.as_nanos() as u64)
            | 1;
        info!(placed_logs = placed.len(), "Leaf decay ready");
        let shared = Arc::new(Shared {
            file,
            state: Mutex::new(State {
                placed,
                rng: seed,
                ..State::default()
            }),
        });
        let _ = SHARED.set(Arc::clone(&shared));
        context.register_event_handler(
            BreakHandler(Arc::clone(&shared)),
            EventPriority::Lowest,
            false,
        );
        context.register_event_handler(PlaceHandler(shared), EventPriority::Lowest, false);
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        if let Some(shared) = SHARED.get() {
            let unsaved = shared.state().save_queued;
            if unsaved {
                shared.save();
            }
        }
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(LeafDecayPlugin);
