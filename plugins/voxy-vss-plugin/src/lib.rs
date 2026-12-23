use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::{CStr, CString},
    fs,
    io::Write,
    os::fd::{AsRawFd, FromRawFd},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Server,
    command::{Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, StringType},
    commands::CommandHandler,
    events::{
        BlockBreakEvent, BlockExplodeEvent, BlockPlaceEvent, EntityExplodeEvent, EventHandler,
        EventPriority, EventRef, PlayerBucketEmptyEvent, PlayerBucketFillEvent,
        PlayerCustomPayloadEvent, PlayerLeaveEvent, ServerTickEndEvent,
    },
    permission,
    wit::pumpkin::plugin::{biomes::Biome, common::BlockPos},
};
use tracing::{debug, info, warn};

mod xaero;

const HANDSHAKE: &str = "lss:handshake_c2s";
const REQUEST: &str = "lss:batch_chunk_req";
const SESSION_CONFIG: &str = "lss:session_config";
const VOXEL_COLUMN: &str = "lss:voxel_column";
const DIRTY_COLUMNS: &str = "lss:dirty_columns";
const PROTOCOL_V18: i32 = 18;
const PROTOCOL_V20: i32 = 20;
/// The only protocol with a LOD cache; clients on another one are served from loaded chunks.
const CACHED_PROTOCOL: i32 = PROTOCOL_V20;
const MAX_REQUESTS_PER_PACKET: usize = 1024;
const DEFAULT_MAX_CHUNKS_PER_TICK: usize = 64;
const DEFAULT_MAX_PENDING_PER_PLAYER: usize = 30_000;
const DEFAULT_BYTES_PER_SECOND_PER_PLAYER: u64 = 48 * 1024 * 1024;
const MAX_PREGEN_RADIUS_CHUNKS: i32 = 512;
const MAX_PREGEN_QUEUED_CHUNKS: usize = 2_000_000;
const BASE_TICK_TIME_BUDGET_MS: f64 = 6.0;
const MAX_TICK_TIME_BUDGET_MS: f64 = 40.0;
const MIN_TICK_TIME_BUDGET_MS: f64 = 1.0;
const TICK_HEADROOM_MS: f64 = 5.0;
const TICK_MSPT: f64 = 50.0;
const SCALE_UP_BELOW_MSPT: f64 = 40.0;
const SCALE_DOWN_ABOVE_MSPT: f64 = 47.0;
const SCALE_FACTOR_UP: f64 = 2.0;
const SCALE_FACTOR_DOWN: f64 = 0.8;
const SCALE_FACTOR_OVERLOADED: f64 = 0.5;
const MIN_SCALE: f64 = 0.25;
const MAX_SCALE: f64 = 32.0;
const ADJUST_INTERVAL_TICKS: u32 = 20;
const MAX_ADAPTIVE_CHUNKS_PER_TICK: usize = 1024;
const MAX_FORCED_CHECKS_PER_TICK: usize = 256;
const MAX_ADAPTIVE_GENERATION_IN_FLIGHT: usize = 2048;
/// How often changed chunks are collected, so building in one chunk is not sent block by block.
const REFRESH_INTERVAL_TICKS: usize = 200;
/// How long a client that asks for a column again is left waiting for the one already sent.
const RESEND_DELAY: Duration = Duration::from_secs(5);
const TICKS_PER_SECOND: u64 = 20;
const PLUGIN_NAME: &str = "pumpkin-voxy-vss";
const LOD_COMMAND: &str = "lod";
const LOD_COMMAND_PERMISSION: &str = "command.lod";

struct VoxyVssPlugin {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    pregen: Arc<Mutex<VecDeque<PregenJob>>>,
    adaptive: Arc<Mutex<Adaptive>>,
    changed: ChangedChunks,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(default)]
struct VssConfig {
    enabled: bool,
    lod_distance_chunks: i32,
    max_chunks_per_tick: usize,
    max_pending_chunks_per_player: usize,
    max_requests_per_packet: usize,
    enable_chunk_generation: bool,
    generation_concurrency_limit_per_player: usize,
    generation_concurrency_limit_global: usize,
    bytes_per_second_limit_per_player: u64,
    bytes_per_second_limit_global: u64,
    data_version: i32,
    adaptive_limits: bool,
    progress_report_interval_seconds: u64,
    /// Xaero's World Map data for clients with the MapSyncer mod; off by default.
    xaero: xaero::XaeroConfig,
}

impl Default for VssConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            lod_distance_chunks: 512,
            max_chunks_per_tick: DEFAULT_MAX_CHUNKS_PER_TICK,
            max_pending_chunks_per_player: DEFAULT_MAX_PENDING_PER_PLAYER,
            max_requests_per_packet: MAX_REQUESTS_PER_PACKET,
            enable_chunk_generation: true,
            generation_concurrency_limit_per_player: 32,
            generation_concurrency_limit_global: 128,
            bytes_per_second_limit_per_player: DEFAULT_BYTES_PER_SECOND_PER_PLAYER,
            bytes_per_second_limit_global: 256 * 1024 * 1024,
            data_version: 4671,
            adaptive_limits: true,
            progress_report_interval_seconds: 10,
            xaero: xaero::XaeroConfig::default(),
        }
    }
}

fn load_config(context: &Context) -> VssConfig {
    let path = PathBuf::from(context.get_data_folder()).join("vss-server-config.json");
    let config = match fs::read_to_string(&path) {
        Ok(contents) => match serde_json::from_str::<VssConfig>(&contents) {
            Ok(config) => config,
            Err(error) => {
                warn!(path = %path.display(), %error, "Invalid Voxy VSS config; using defaults");
                VssConfig::default()
            }
        },
        Err(_) => {
            let config = VssConfig::default();
            if let Some(parent) = path.parent()
                && let Err(error) = fs::create_dir_all(parent)
            {
                warn!(path = %parent.display(), %error, "Could not create Voxy VSS data directory");
            }
            if let Ok(contents) = serde_json::to_string_pretty(&config)
                && let Err(error) = fs::write(&path, contents)
            {
                warn!(path = %path.display(), %error, "Could not write default Voxy VSS config");
            }
            config
        }
    };
    VssConfig {
        lod_distance_chunks: config.lod_distance_chunks.clamp(1, 512),
        max_chunks_per_tick: config.max_chunks_per_tick.clamp(1, 256),
        max_pending_chunks_per_player: config.max_pending_chunks_per_player.clamp(1, 50_000),
        max_requests_per_packet: config.max_requests_per_packet.clamp(1, 4096),
        generation_concurrency_limit_per_player: config
            .generation_concurrency_limit_per_player
            .clamp(1, 128),
        generation_concurrency_limit_global: config
            .generation_concurrency_limit_global
            .clamp(1, 512),
        bytes_per_second_limit_per_player: config.bytes_per_second_limit_per_player.max(1_048_576),
        bytes_per_second_limit_global: config.bytes_per_second_limit_global.max(1_048_576),
        data_version: config.data_version.max(0),
        progress_report_interval_seconds: config.progress_report_interval_seconds.clamp(1, 3600),
        ..config
    }
}

struct Session {
    protocol: i32,
    queue: VecDeque<(i32, i32)>,
    queued: HashSet<(i32, i32)>,
    forced: HashSet<(i32, i32)>,
    forced_queue: VecDeque<(i32, i32)>,
    /// `world_key` of the world the queue and force tickets belong to.
    world: Option<String>,
    /// Bytes this player may still be sent, see [`refill`].
    send_credit: i64,
    /// Columns sent in the last [`RESEND_DELAY`].
    sent: HashMap<(i32, i32), Instant>,
}

/// Adds one tick of a byte limit. A column is sent while there is credit left and can take it
/// below zero, so a column larger than one tick's share still goes out.
fn refill(credit: i64, bytes_per_second: u64) -> i64 {
    let per_tick = i64::try_from(bytes_per_second / TICKS_PER_SECOND).unwrap_or(i64::MAX);
    credit.saturating_add(per_tick).min(per_tick)
}

/// Whether `world` is the server's own world for its dimension, not one made by a plugin.
pub(crate) fn is_main_world(server: &Server, world: &pumpkin_plugin_api::world::World) -> bool {
    let dimension = world.get_dimension();
    server
        .get_all_worlds()
        .into_iter()
        .find(|other| other.get_dimension() == dimension)
        .is_none_or(|main| main.get_name() == world.get_name())
}

/// Identifies a world for caching and job lookup. Plugin-created worlds share a dimension with
/// a main world, so they also carry their own name; main worlds keep the bare dimension.
fn world_key(server: &Server, world: &pumpkin_plugin_api::world::World) -> String {
    let dimension = world.get_dimension();
    if is_main_world(server, world) {
        dimension
    } else {
        format!("{}/{dimension}", world.get_name())
    }
}

/// The level key the client has for `world`: the server gives plugin worlds `pumpkin:<name>`,
/// so their LODs do not end up in the main world's storage on the client.
fn client_dimension(server: &Server, world: &pumpkin_plugin_api::world::World) -> String {
    if is_main_world(server, world) {
        return world.get_dimension();
    }
    let path: String = world
        .get_name()
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("pumpkin:{path}")
}

/// Only the main worlds keep a LOD cache. Plugin worlds such as the hub and the flat test
/// world are cheap to regenerate, and caching their whole LOD radius, one file per column,
/// filled the disk.
fn caches_world(key: &str) -> bool {
    !key.contains('/')
}

/// Moves a session to the world `key`. Requests and force tickets from another world must not
/// be answered with this world's chunks, so they are dropped; returns the previous world's
/// tickets for the caller to release.
fn enter_world(session: &mut Session, key: &str) -> Option<(String, HashSet<(i32, i32)>)> {
    if session.world.as_deref() == Some(key) {
        return None;
    }
    let previous = session.world.replace(key.to_owned());
    session.queue.clear();
    session.queued.clear();
    session.forced_queue.clear();
    session.sent.clear();
    let forced = std::mem::take(&mut session.forced);
    previous.map(|previous| (previous, forced))
}

fn release_tickets(server: &Server, key: &str, tickets: impl IntoIterator<Item = (i32, i32)>) {
    if let Some(world) = find_world(server, key) {
        for (cx, cz) in tickets {
            world.set_chunk_force_loaded(cx, cz, false);
        }
    }
}

fn find_world(server: &Server, key: &str) -> Option<pumpkin_plugin_api::world::World> {
    server
        .get_all_worlds()
        .into_iter()
        .find(|world| world_key(server, world) == key)
}

impl Plugin for VoxyVssPlugin {
    fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            pregen: Arc::new(Mutex::new(VecDeque::new())),
            adaptive: Arc::new(Mutex::new(Adaptive::default())),
            changed: ChangedChunks::default(),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: PLUGIN_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "Voxy Server-Side LOD support for Pumpkin".into(),
            dependencies: vec![],
            permissions: vec![
                pumpkin_plugin_api::permissions::FS_READ_DATA.into(),
                pumpkin_plugin_api::permissions::FS_WRITE_DATA.into(),
            ],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let config = Arc::new(load_config(&context));
        let cache_dir = Arc::new(PathBuf::from(context.get_data_folder()).join("lod-cache"));
        if let Err(error) = fs::create_dir_all(&*cache_dir) {
            warn!(path = %cache_dir.display(), %error, "Could not create Voxy LOD cache directory");
        }
        // Plugin instances are constructed by the host; store the loaded settings in each
        // event handler so configuration remains immutable during request processing.
        context.register_event_handler(
            CustomPayloadHandler {
                sessions: Arc::clone(&self.sessions),
                config: Arc::clone(&config),
            },
            EventPriority::Normal,
            false,
        );
        context.register_event_handler(
            LeaveHandler {
                sessions: Arc::clone(&self.sessions),
            },
            EventPriority::Normal,
            false,
        );
        context.register_event_handler(
            TickHandler {
                sessions: Arc::clone(&self.sessions),
                pregen: Arc::clone(&self.pregen),
                adaptive: Arc::clone(&self.adaptive),
                config: Arc::clone(&config),
                cache_dir,
                turn: AtomicUsize::new(0),
                send_credit: AtomicI64::new(0),
                changed: self.changed.clone(),
                refresh: Mutex::new(VecDeque::new()),
                refresh_ticks: AtomicUsize::new(0),
            },
            EventPriority::Normal,
            false,
        );
        if config.enabled {
            macro_rules! watch_changes {
                ($($event:ty),*) => {$(
                    context.register_event_handler::<$event, _>(
                        ChangeHandler(self.changed.clone()),
                        EventPriority::Lowest,
                        false,
                    );
                )*};
            }
            watch_changes!(
                BlockPlaceEvent,
                BlockBreakEvent,
                BlockExplodeEvent,
                EntityExplodeEvent,
                PlayerBucketEmptyEvent,
                PlayerBucketFillEvent
            );
        }
        xaero::register(
            &context,
            config.xaero.clone(),
            &PathBuf::from(context.get_data_folder()),
        )?;
        register_lod_command(
            &context,
            Arc::clone(&self.pregen),
            Arc::clone(&self.adaptive),
            Arc::clone(&config),
        )
        .await;
        info!(
            config_path = "plugins/data/pumpkin-voxy-vss/vss-server-config.json",
            enabled = config.enabled,
            lod_distance_chunks = config.lod_distance_chunks,
            max_chunks_per_tick = config.max_chunks_per_tick,
            max_pending_chunks_per_player = config.max_pending_chunks_per_player,
            enable_chunk_generation = config.enable_chunk_generation,
            generation_concurrency_limit_per_player =
                config.generation_concurrency_limit_per_player,
            adaptive_limits = config.adaptive_limits,
            "Voxy VSS plugin loaded"
        );
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        xaero::flush();
        info!("Voxy VSS plugin unloaded");
        Ok(())
    }
}

async fn register_lod_command(
    context: &Context,
    pregen: Arc<Mutex<VecDeque<PregenJob>>>,
    adaptive: Arc<Mutex<Adaptive>>,
    config: Arc<VssConfig>,
) {
    // An unregistered node denies everyone, so the command needs its own registered permission.
    let permission = permission::Permission {
        node: format!("{PLUGIN_NAME}:{LOD_COMMAND_PERMISSION}"),
        description: "Allows pre-generating Voxy LOD areas".into(),
        default: permission::PermissionDefault::Op(permission::PermissionLevel::Two),
        children: vec![],
    };
    if let Err(error) = context.register_permission(&permission) {
        warn!(%error, "Could not register the LOD command permission");
    }

    let radius = CommandNode::argument(
        "radius",
        &ArgumentType::Integer((Some(1), Some(MAX_PREGEN_RADIUS_CHUNKS))),
    );
    let mode_node = |name: &str, mode: PregenMode| {
        CommandNode::literal(name).execute(LodCommandHandler {
            action: LodAction::Pregen(mode),
            pregen: Arc::clone(&pregen),
            adaptive: Arc::clone(&adaptive),
            config: Arc::clone(&config),
        })
    };
    let radius = radius
        .then(mode_node("lodonly", PregenMode::LodOnly))
        .then(mode_node("chunkonly", PregenMode::ChunkOnly));
    let radius = radius.execute(LodCommandHandler {
        action: LodAction::Pregen(PregenMode::Both),
        pregen: Arc::clone(&pregen),
        adaptive: Arc::clone(&adaptive),
        config: Arc::clone(&config),
    });
    let z = CommandNode::argument("z", &ArgumentType::String(StringType::SingleWord));
    let z = z.then(radius);
    let x = CommandNode::argument("x", &ArgumentType::String(StringType::SingleWord));
    let x = x.then(z);
    let pregen_node = CommandNode::literal("pregen");
    let pregen_node = pregen_node.then(x);
    let status = CommandNode::literal("status");
    let status = status.execute(LodCommandHandler {
        action: LodAction::Status,
        pregen: Arc::clone(&pregen),
        adaptive: Arc::clone(&adaptive),
        config: Arc::clone(&config),
    });
    let cancel = CommandNode::literal("cancel");
    let cancel = cancel.execute(LodCommandHandler {
        action: LodAction::Cancel,
        pregen,
        adaptive,
        config,
    });
    // `/voxy` and `/vss` are taken by the client mod, so the server command uses its own root.
    let command = Command::new(&[LOD_COMMAND.into()], "Pre-generate and cache Voxy LODs");
    let command = command.then(pregen_node).then(status).then(cancel);
    context
        .register_command(command, LOD_COMMAND_PERMISSION.to_string())
        .await;
}

/// A server-wide pre-generation area, processed on the tick independently of any player.
struct PregenJob {
    dimension: String,
    world: String,
    center: (i32, i32),
    radius: i32,
    mode: PregenMode,
    total: usize,
    done: usize,
    pending: VecDeque<(i32, i32)>,
    forced: VecDeque<(i32, i32)>,
    started: std::time::Instant,
    last_report: std::time::Instant,
    done_at_last_report: usize,
}

/// What a pre-generation job produces.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PregenMode {
    /// Chunks and their cached LOD columns.
    Both,
    /// Only the cached LOD columns; the world is not saved when the job ends.
    LodOnly,
    /// Only the chunks; no LOD columns are cached.
    ChunkOnly,
}

#[derive(Clone, Copy)]
enum LodAction {
    Pregen(PregenMode),
    Status,
    Cancel,
}

struct LodCommandHandler {
    action: LodAction,
    pregen: Arc<Mutex<VecDeque<PregenJob>>>,
    adaptive: Arc<Mutex<Adaptive>>,
    config: Arc<VssConfig>,
}

impl CommandHandler for LodCommandHandler {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: pumpkin_plugin_api::command::ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        let text = |message: &str| {
            pumpkin_plugin_api::wit::pumpkin::plugin::text::TextComponent::text(message)
        };
        if !sender.has_permission_level(pumpkin_plugin_api::command_wit::PermissionLevel::Two) {
            sender.send_error(text(
                "You need operator permission level 2 to use this command.",
            ));
            return Ok(0);
        }
        let Ok(mut jobs) = self.pregen.lock() else {
            sender.send_error(text("Voxy pre-generation state is unavailable."));
            return Ok(0);
        };
        match self.action {
            LodAction::Status => {
                if jobs.is_empty() {
                    sender.send_message(text("No LOD pre-generation is running."));
                    return Ok(1);
                }
                if let Ok(adaptive) = self.adaptive.lock() {
                    let limits = adaptive.limits(&self.config, server.get_player_count() > 0);
                    sender.send_message(text(&format!(
                        "MSPT {:.1} | scale x{:.2} | {} chunks/tick | {} generating at once",
                        limits.mspt, limits.scale, limits.chunks_per_tick, limits.generation_global
                    )));
                }
                for (index, job) in jobs.iter().enumerate() {
                    let state = if index == 0 { "running" } else { "queued" };
                    sender.send_message(text(&format!(
                        "[{state}] {} around chunk {} {} radius {}: {}/{} chunks ({:.1}%)",
                        job.world,
                        job.center.0,
                        job.center.1,
                        job.radius,
                        job.done,
                        job.total,
                        job.done as f64 * 100.0 / job.total.max(1) as f64,
                    )));
                }
                Ok(1)
            }
            LodAction::Cancel => {
                let cancelled = jobs.len();
                let worlds = server.get_all_worlds();
                for job in jobs.drain(..) {
                    if let Some(world) = worlds.iter().find(|w| world_key(&server, w) == job.world)
                    {
                        for (cx, cz) in job.forced {
                            world.set_chunk_force_loaded(cx, cz, false);
                        }
                    }
                }
                info!(jobs = cancelled, "Cancelled Voxy LOD pre-generation");
                sender.send_message(text(&format!(
                    "Cancelled {cancelled} LOD pre-generation job(s)."
                )));
                Ok(1)
            }
            LodAction::Pregen(mode) => {
                let parse_arg = |key| match args.get_value(key) {
                    Arg::Simple(value) => value.parse::<i32>().ok(),
                    Arg::Num(Ok(pumpkin_plugin_api::command_wit::Number::Int32(value))) => {
                        Some(value)
                    }
                    _ => None,
                };
                let (Some(x), Some(z), Some(radius)) =
                    (parse_arg("x"), parse_arg("z"), parse_arg("radius"))
                else {
                    sender.send_error(text(
                        "Usage: /lod pregen <block-x> <block-z> <radius-in-chunks> [lodonly|chunkonly]",
                    ));
                    return Ok(0);
                };
                if !(1..=MAX_PREGEN_RADIUS_CHUNKS).contains(&radius) {
                    sender.send_error(text(&format!(
                        "Radius must be between 1 and {MAX_PREGEN_RADIUS_CHUNKS} chunks."
                    )));
                    return Ok(0);
                }
                // The console has no world of its own, so it pre-generates the default world.
                let Some(world) = sender
                    .world()
                    .or_else(|| server.get_all_worlds().into_iter().next())
                else {
                    sender.send_error(text("No world is loaded."));
                    return Ok(0);
                };
                let center = (x.div_euclid(16), z.div_euclid(16));
                let mut offsets = Vec::new();
                for dx in -radius..=radius {
                    for dz in -radius..=radius {
                        let distance =
                            i64::from(dx) * i64::from(dx) + i64::from(dz) * i64::from(dz);
                        if distance <= i64::from(radius) * i64::from(radius) {
                            offsets.push((distance, dx, dz));
                        }
                    }
                }
                // Inside out, so the area around the center is usable first.
                offsets.sort_unstable();
                let pending: VecDeque<_> = offsets
                    .into_iter()
                    .map(|(_, dx, dz)| (center.0.saturating_add(dx), center.1.saturating_add(dz)))
                    .collect();
                let queued_total: usize = jobs.iter().map(|job| job.pending.len()).sum();
                if queued_total.saturating_add(pending.len()) > MAX_PREGEN_QUEUED_CHUNKS {
                    sender.send_error(text(
                        "Too many chunks are already queued; wait or run /lod cancel.",
                    ));
                    return Ok(0);
                }
                let total = pending.len();
                let dimension = client_dimension(&server, &world);
                let key = world_key(&server, &world);
                info!(
                    world = %key,
                    center_chunk_x = center.0,
                    center_chunk_z = center.1,
                    radius_chunks = radius,
                    queued_chunks = total,
                    "Queued Voxy LOD pre-generation"
                );
                sender.send_message(text(&format!(
                    "Queued {total} chunks in {key} within {radius} chunks of chunk {} {}. Use /lod status to follow progress.",
                    center.0, center.1
                )));
                jobs.push_back(PregenJob {
                    world: key,
                    dimension,
                    center,
                    radius,
                    mode,
                    total,
                    done: 0,
                    pending,
                    forced: VecDeque::new(),
                    started: std::time::Instant::now(),
                    last_report: std::time::Instant::now(),
                    done_at_last_report: 0,
                });
                Ok(1)
            }
        }
    }
}

struct CustomPayloadHandler {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    config: Arc<VssConfig>,
}

impl EventHandler<PlayerCustomPayloadEvent> for CustomPayloadHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerCustomPayloadEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        match event.channel.as_str() {
            HANDSHAKE => {
                let Some((version, _capabilities)) = decode_handshake(&event.data) else {
                    warn!(player = %event.player.get_name(), "Ignoring malformed Voxy VSS handshake");
                    return;
                };
                let player_name = event.player.get_name();
                info!(player = %player_name, protocol = version, "Received Voxy VSS handshake");

                if !matches!(version, PROTOCOL_V18 | PROTOCOL_V20) {
                    warn!(player = %player_name, protocol = version, "Voxy VSS protocol is unsupported; expected 18 or 20");
                    return;
                }

                if let Ok(mut sessions) = self.sessions.lock() {
                    sessions.insert(
                        player_name.clone(),
                        Session {
                            protocol: version,
                            queue: VecDeque::new(),
                            queued: HashSet::new(),
                            forced: HashSet::new(),
                            forced_queue: VecDeque::new(),
                            world: None,
                            send_credit: 0,
                            sent: HashMap::new(),
                        },
                    );
                }

                let mut response = Vec::new();
                write_varint(&mut response, version);
                response.push(u8::from(self.config.enabled));
                write_varint(&mut response, self.config.lod_distance_chunks);
                response.push(u8::from(
                    self.config.enabled && self.config.enable_chunk_generation,
                ));
                if version == PROTOCOL_V20 {
                    write_varint(&mut response, self.config.data_version);
                }

                if let Some(java_player) = event.player.as_java() {
                    java_player
                        .send_custom_payload(SESSION_CONFIG.to_string(), response)
                        .await;
                    info!(player = %player_name, protocol = version, "Accepted Voxy VSS session");
                } else {
                    warn!(player = %player_name, "Voxy VSS handshake arrived for a non-Java player");
                }
            }
            REQUEST => {
                let player_name = event.player.get_name();
                if self.config.enabled {
                    let Some(requests) =
                        decode_requests(&event.data, self.config.max_requests_per_packet)
                    else {
                        warn!(player = %player_name, "Ignoring malformed Voxy VSS chunk request");
                        return;
                    };
                    let (player_x, _, player_z) = event.player.get_position();
                    let request_center = (
                        (player_x.floor() as i32).div_euclid(16),
                        (player_z.floor() as i32).div_euclid(16),
                    );
                    let world = event.player.get_world();
                    let key = world_key(&server, &world);
                    let mut dropped = 0;
                    let mut stale_tickets = Vec::new();
                    let mut left = None;
                    if let Ok(mut sessions) = self.sessions.lock()
                        && let Some(session) = sessions.get_mut(&player_name)
                    {
                        left = enter_world(session, &key);
                        let wanted: HashSet<_> = requests.iter().copied().collect();
                        stale_tickets.extend(
                            session
                                .forced
                                .iter()
                                .filter(|position| !wanted.contains(position))
                                .copied(),
                        );
                        for position in &stale_tickets {
                            session.forced.remove(position);
                        }
                        session
                            .forced_queue
                            .retain(|position| session.forced.contains(position));

                        // Each request packet is the client's complete current want-set.
                        // Replacing the backlog prevents old or synthetic work from hiding
                        // newly requested columns after movement or a radius change.
                        session.queue.clear();
                        session.queued.clear();
                        session.sent.retain(|_, sent| sent.elapsed() < RESEND_DELAY);
                        for position in requests {
                            if session.forced.contains(&position)
                                || session.sent.contains_key(&position)
                            {
                                continue;
                            }
                            if session.queue.len() >= self.config.max_pending_chunks_per_player {
                                dropped += 1;
                                continue;
                            }
                            if session.queued.insert(position) {
                                session.queue.push_back(position);
                            }
                        }
                        debug!(
                            player = %player_name,
                            center_x = request_center.0,
                            center_z = request_center.1,
                            queued = session.queue.len(),
                            dropped,
                            "Replaced Voxy VSS request set"
                        );
                    }
                    if let Some((previous, forced)) = left {
                        release_tickets(&server, &previous, forced);
                    }
                    for (cx, cz) in stale_tickets {
                        world.set_chunk_force_loaded(cx, cz, false);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Per-tick work limits, scaled from the configured base values by the MSPT controller.
#[derive(Clone, Copy)]
struct TickLimits {
    chunks_per_tick: usize,
    generation_global: usize,
    generation_per_player: usize,
    time_budget: std::time::Duration,
    scale: f64,
    mspt: f64,
}

/// MSPT feedback state shared by the tick handler and `/lod status`.
struct Adaptive {
    scale: f64,
    /// The server's MSPT, as /tps reports it.
    mspt: f64,
    server_mspt: f64,
    ticks_since_adjust: u32,
    own_tick_time: std::time::Duration,
    saturated: bool,
}

impl Default for Adaptive {
    fn default() -> Self {
        Self {
            scale: 1.0,
            mspt: 0.0,
            server_mspt: 0.0,
            ticks_since_adjust: 0,
            own_tick_time: std::time::Duration::ZERO,
            saturated: false,
        }
    }
}

impl Adaptive {
    /// Grows the limits while the server has headroom and work is waiting, and backs off as
    /// MSPT approaches the 50 ms tick (20 TPS).
    fn adjust(&mut self, server_mspt: f64) {
        self.own_tick_time = std::time::Duration::ZERO;
        // The same figure /tps shows: the plugin's own tick time is already inside the server's
        // tick, and the per-tick time budget keeps it from growing past 50 ms.
        self.server_mspt = server_mspt;
        self.mspt = server_mspt;
        let mspt = self.mspt;
        let factor = if mspt >= TICK_MSPT {
            SCALE_FACTOR_OVERLOADED
        } else if mspt > SCALE_DOWN_ABOVE_MSPT {
            SCALE_FACTOR_DOWN
        } else if mspt < SCALE_UP_BELOW_MSPT && self.saturated {
            SCALE_FACTOR_UP
        } else {
            1.0
        };
        self.scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        self.saturated = false;
    }

    fn limits(&self, config: &VssConfig, players_online: bool) -> TickLimits {
        let scale = if config.adaptive_limits && players_online {
            // A tick filled up to 50 ms is still on time, but delays everything players do.
            self.scale.min(1.0)
        } else if config.adaptive_limits {
            self.scale
        } else {
            1.0
        };
        let scaled =
            |base: usize, cap: usize| ((base as f64 * scale).round() as usize).clamp(1, cap);
        TickLimits {
            chunks_per_tick: scaled(config.max_chunks_per_tick, MAX_ADAPTIVE_CHUNKS_PER_TICK),
            generation_global: scaled(
                config.generation_concurrency_limit_global,
                MAX_ADAPTIVE_GENERATION_IN_FLIGHT,
            ),
            generation_per_player: scaled(
                config.generation_concurrency_limit_per_player,
                MAX_ADAPTIVE_GENERATION_IN_FLIGHT,
            ),
            // The rest of the tick keeps its share: never plan past the 50 ms tick minus headroom.
            time_budget: std::time::Duration::from_secs_f64(
                (BASE_TICK_TIME_BUDGET_MS * scale)
                    .min(MAX_TICK_TIME_BUDGET_MS)
                    .min(
                        (TICK_MSPT - TICK_HEADROOM_MS - self.server_mspt)
                            .max(MIN_TICK_TIME_BUDGET_MS),
                    )
                    / 1000.0,
            ),
            scale,
            mspt: self.mspt,
        }
    }
}

fn format_duration(seconds: f64) -> String {
    if !seconds.is_finite() {
        return "?".into();
    }
    let seconds = seconds.max(0.0) as u64;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// Sends a progress line to the console and to every online operator.
fn broadcast_to_ops(server: &Server, message: &str) {
    info!("{message}");
    for player in server.get_all_players() {
        if !matches!(
            player.get_permission_level(),
            pumpkin_plugin_api::permission::PermissionLevel::Zero
                | pumpkin_plugin_api::permission::PermissionLevel::One
        ) {
            player.send_system_message(
                pumpkin_plugin_api::wit::pumpkin::plugin::text::TextComponent::text(message),
                false,
            );
        }
    }
}

struct TickHandler {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    pregen: Arc<Mutex<VecDeque<PregenJob>>>,
    adaptive: Arc<Mutex<Adaptive>>,
    config: Arc<VssConfig>,
    cache_dir: Arc<PathBuf>,
    /// Which player goes first.
    turn: AtomicUsize,
    /// Bytes that may still be sent to all players together, see [`refill`].
    send_credit: AtomicI64,
    changed: ChangedChunks,
    /// Changed chunks by `world_key`, waiting for their column to be written again.
    refresh: Mutex<VecDeque<(String, (i32, i32))>>,
    refresh_ticks: AtomicUsize,
}

impl EventHandler<ServerTickEndEvent> for TickHandler {
    async fn handle(&self, server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        if !self.config.enabled {
            return;
        }
        // Column serialization and cache I/O run on the tick thread, so cap the time spent per tick.
        let tick_started = std::time::Instant::now();
        let Ok(limits) = self.adaptive.lock().map(|mut adaptive| {
            adaptive.ticks_since_adjust += 1;
            if adaptive.ticks_since_adjust >= ADJUST_INTERVAL_TICKS {
                adaptive.ticks_since_adjust = 0;
                adaptive.adjust(server.get_mspt());
            }
            adaptive.limits(&self.config, server.get_player_count() > 0)
        }) else {
            return;
        };
        let players_saturated = self.tick_players(&server, tick_started, &limits).await;
        self.tick_changed(&server, tick_started, &limits).await;
        let pregen_saturated = self.tick_pregen(&server, tick_started, &limits).await;
        if let Ok(mut adaptive) = self.adaptive.lock() {
            adaptive.own_tick_time += tick_started.elapsed();
            adaptive.saturated |= players_saturated || pregen_saturated;
        }
    }
}

impl TickHandler {
    /// Returns whether a limit held back waiting work.
    async fn tick_players(
        &self,
        server: &Server,
        tick_started: std::time::Instant,
        limits: &TickLimits,
    ) -> bool {
        let mut saturated = false;
        // The names that have work, and how many force-loaded chunks each one waits for.
        let mut players: Vec<(String, usize)> = self.sessions.lock().map_or_else(
            |_| Vec::new(),
            |sessions| {
                sessions
                    .iter()
                    .filter(|(_, session)| !session.queue.is_empty() || !session.forced.is_empty())
                    .map(|(name, session)| (name.clone(), session.forced_queue.len()))
                    .collect()
            },
        );
        if players.is_empty() {
            return false;
        }
        // Everyone gets an equal share of the time, and another one goes first every tick.
        let count = players.len();
        players.sort_unstable();
        players.rotate_left(self.turn.fetch_add(1, Ordering::Relaxed) % count);
        let mut global_credit = refill(
            self.send_credit.load(Ordering::Relaxed),
            self.config.bytes_per_second_limit_global,
        );
        for (index, (name, mut forced_checks)) in players.into_iter().enumerate() {
            let share = limits
                .time_budget
                .saturating_sub(tick_started.elapsed())
                .div_f64((count - index) as f64);
            let deadline = std::time::Instant::now() + share;
            let Some(player) = server.get_player_by_name(&name) else {
                continue;
            };
            let world = player.get_world();
            let dimension = client_dimension(server, &world);
            let key = world_key(server, &world);
            let session_state = self.sessions.lock().ok().and_then(|mut sessions| {
                let session = sessions.get_mut(&name)?;
                let left = enter_world(session, &key);
                session.send_credit = refill(
                    session.send_credit,
                    self.config.bytes_per_second_limit_per_player,
                );
                Some((session.protocol, left, session.send_credit))
            });
            let Some((protocol, left, mut player_credit)) = session_state else {
                continue;
            };
            if let Some((previous, forced)) = left {
                release_tickets(server, &previous, forced);
            }
            let Some(java_player) = player.as_java() else {
                continue;
            };
            for iteration in 0..=limits.chunks_per_tick {
                if std::time::Instant::now() >= deadline || player_credit <= 0 || global_credit <= 0
                {
                    saturated = true;
                    break;
                }
                let Some((position, was_forced)) =
                    self.sessions.lock().ok().and_then(|mut sessions| {
                        let session = sessions.get_mut(&name)?;
                        // Each chunk still loading is looked at once per tick, not over and over.
                        while forced_checks > 0 {
                            forced_checks -= 1;
                            if let Some(position) = session.forced_queue.pop_front()
                                && session.forced.contains(&position)
                            {
                                return Some((position, true));
                            }
                        }
                        let position = session.queue.pop_front()?;
                        session.queued.remove(&position);
                        Some((position, false))
                    })
                else {
                    break;
                };
                if iteration == limits.chunks_per_tick {
                    if was_forced {
                        self.poll_again(&name, position);
                    } else {
                        self.requeue(&name, position, true);
                    }
                    saturated = true;
                    break;
                }
                let (cx, cz) = position;
                let caches_column = protocol == CACHED_PROTOCOL && caches_world(&key);
                let cache_path =
                    lod_cache_path(&self.cache_dir, &key, self.config.data_version, cx, cz);
                // A cached column needs no chunk, so check it first to avoid loading chunks and their entities.
                // A force-loaded one was not in the cache when it was asked for.
                let cached_column = if !was_forced && caches_column {
                    fs::read(&cache_path).ok().map(repair_biome_names)
                } else {
                    None
                };
                let chunk = if cached_column.is_some() {
                    None
                } else {
                    let Some(chunk) = world.get_chunk(cx, cz) else {
                        if self.config.enable_chunk_generation {
                            let pregen_forced = self.pregen_forced_count();
                            let (already_forced, player_has_slot, has_global_slot) = self
                                .sessions
                                .lock()
                                .ok()
                                .and_then(|sessions| {
                                    let session = sessions.get(&name)?;
                                    let forced_count: usize =
                                        sessions.values().map(|session| session.forced.len()).sum();
                                    Some((
                                        session.forced.contains(&position),
                                        session.forced.len() < limits.generation_per_player,
                                        forced_count + pregen_forced < limits.generation_global,
                                    ))
                                })
                                .unwrap_or_default();
                            if !already_forced && player_has_slot && has_global_slot {
                                world.set_chunk_force_loaded(cx, cz, true);
                                if let Ok(mut sessions) = self.sessions.lock()
                                    && let Some(session) = sessions.get_mut(&name)
                                {
                                    session.forced.insert(position);
                                    session.forced_queue.push_back(position);
                                    debug!(
                                        player = %name,
                                        chunk_x = cx,
                                        chunk_z = cz,
                                        forced_chunks = session.forced.len(),
                                        "Requested Voxy VSS chunk generation"
                                    );
                                }
                            } else if already_forced {
                                self.poll_again(&name, position);
                            } else {
                                self.requeue(&name, position, false);
                                saturated = true;
                                break;
                            }
                        }
                        continue;
                    };
                    if caches_world(&key) {
                        xaero::capture_hook(&world.get_dimension(), cx, cz, &chunk);
                    }
                    Some(chunk)
                };
                let cache_hit = cached_column.is_some();
                let column = cached_column.or_else(|| {
                    let sections = read_column(chunk.as_ref()?)?;
                    serialize_column(&encode_sections(&sections)?, &dimension, cx, cz, protocol)
                });
                let Some(column) = column else {
                    warn!(
                        player = %name,
                        chunk_x = cx,
                        chunk_z = cz,
                        "Could not serialize Voxy VSS chunk"
                    );
                    if self.release_session_ticket(&name, position) {
                        world.set_chunk_force_loaded(cx, cz, false);
                    }
                    continue;
                };
                if !cache_hit && caches_column {
                    save_column(&cache_path, &column);
                }
                let column_bytes = i64::try_from(column.len()).unwrap_or(i64::MAX);
                let player_allowed = self.sessions.lock().ok().is_some_and(|mut sessions| {
                    let Some(session) = sessions.get_mut(&name) else {
                        return false;
                    };
                    session.forced_queue.retain(|pending| *pending != position);
                    if session.forced.remove(&position) {
                        world.set_chunk_force_loaded(cx, cz, false);
                    }
                    session.sent.insert(position, Instant::now());
                    true
                });
                if player_allowed {
                    java_player
                        .send_custom_payload(VOXEL_COLUMN.to_string(), column)
                        .await;
                    global_credit -= column_bytes;
                    player_credit -= column_bytes;
                }
            }
            if let Ok(mut sessions) = self.sessions.lock()
                && let Some(session) = sessions.get_mut(&name)
            {
                session.send_credit = player_credit;
            }
        }
        self.send_credit.store(global_credit, Ordering::Relaxed);
        saturated
    }

    /// Writes the cached columns of changed chunks again and tells the clients to ask for them.
    async fn tick_changed(
        &self,
        server: &Server,
        tick_started: std::time::Instant,
        limits: &TickLimits,
    ) {
        let ticks = self.refresh_ticks.fetch_add(1, Ordering::Relaxed);
        if ticks % REFRESH_INTERVAL_TICKS == 0
            && let Ok(mut refresh) = self.refresh.lock()
        {
            refresh.extend(self.changed.take());
        }
        let mut refreshed: HashMap<String, Vec<(i32, i32)>> = HashMap::new();
        for processed in 0..limits.chunks_per_tick {
            if processed > 0 && tick_started.elapsed() >= limits.time_budget {
                break;
            }
            let Some((key, (cx, cz))) = self
                .refresh
                .lock()
                .ok()
                .and_then(|mut refresh| refresh.pop_front())
            else {
                break;
            };
            let Some(world) = find_world(server, &key) else {
                continue;
            };
            if caches_world(&key) {
                let Some(chunk) = world.get_chunk(cx, cz) else {
                    // Its new blocks can only be read once it is loaded again
                    self.changed.insert(key, [(cx, cz)]);
                    continue;
                };
                xaero::capture_hook(&world.get_dimension(), cx, cz, &chunk);
                let dimension = client_dimension(server, &world);
                self.cache_pregen_column(&chunk, &key, &dimension, cx, cz);
            }
            refreshed.entry(key).or_default().push((cx, cz));
        }
        for (key, positions) in refreshed {
            self.announce_changes(server, &key, &positions).await;
        }
    }

    async fn announce_changes(&self, server: &Server, key: &str, positions: &[(i32, i32)]) {
        let names: Vec<String> = self.sessions.lock().map_or_else(
            |_| Vec::new(),
            |mut sessions| {
                sessions
                    .iter_mut()
                    .filter(|(_, session)| session.world.as_deref() == Some(key))
                    .map(|(name, session)| {
                        for position in positions {
                            session.sent.remove(position);
                        }
                        name.clone()
                    })
                    .collect()
            },
        );
        for name in names {
            let Some(player) = server.get_player_by_name(&name) else {
                continue;
            };
            let (x, _, z) = player.get_position();
            let center_x = (x.floor() as i32).div_euclid(16);
            let center_z = (z.floor() as i32).div_euclid(16);
            let near: Vec<_> = positions
                .iter()
                .filter(|(cx, cz)| {
                    (cx - center_x).abs().max((cz - center_z).abs())
                        <= self.config.lod_distance_chunks
                })
                .collect();
            let Some(java_player) = player.as_java().filter(|_| !near.is_empty()) else {
                continue;
            };
            let mut payload = Vec::with_capacity(near.len() * 8 + 5);
            write_varint(&mut payload, near.len() as i32);
            for (cx, cz) in near {
                payload.extend_from_slice(&cx.to_be_bytes());
                payload.extend_from_slice(&cz.to_be_bytes());
            }
            java_player
                .send_custom_payload(DIRTY_COLUMNS.to_string(), payload)
                .await;
        }
    }

    /// Advances the first queued pre-generation job; it needs no player and no Voxy session.
    /// Returns whether a limit held back waiting work.
    async fn tick_pregen(
        &self,
        server: &Server,
        tick_started: std::time::Instant,
        limits: &TickLimits,
    ) -> bool {
        let Some((key, dimension, forced, mode)) = self.pregen.lock().ok().and_then(|mut jobs| {
            let job = jobs.front_mut()?;
            Some((
                job.world.clone(),
                job.dimension.clone(),
                job.forced.drain(..).collect::<Vec<_>>(),
                job.mode,
            ))
        }) else {
            return false;
        };
        let Some(world) = find_world(server, &key) else {
            warn!(world = %key, "World for Voxy LOD pre-generation is gone; dropping the job");
            if let Ok(mut jobs) = self.pregen.lock() {
                jobs.pop_front();
            }
            return false;
        };
        let session_forced: usize = self.sessions.lock().map_or(0, |sessions| {
            sessions.values().map(|session| session.forced.len()).sum()
        });
        let generation_limit = limits
            .generation_global
            .saturating_sub(session_forced)
            .max(1);
        let has_time = || tick_started.elapsed() < limits.time_budget;
        let mut processed = 0;
        let mut saturated = false;

        // Chunks force-loaded on earlier ticks are cached as soon as they are loaded.
        // Only a bounded slice is polled per tick; the rest rotates to the front for the next one.
        let mut unchecked = VecDeque::new();
        let mut not_ready = VecDeque::new();
        let mut checks = 0;
        for (cx, cz) in forced {
            if checks >= MAX_FORCED_CHECKS_PER_TICK
                || processed >= limits.chunks_per_tick
                || !has_time()
            {
                unchecked.push_back((cx, cz));
                continue;
            }
            checks += 1;
            if let Some(chunk) = world.get_chunk(cx, cz) {
                if caches_world(&key) {
                    xaero::capture_hook(&world.get_dimension(), cx, cz, &chunk);
                }
                if mode != PregenMode::ChunkOnly {
                    self.cache_pregen_column(&chunk, &key, &dimension, cx, cz);
                }
                world.set_chunk_force_loaded(cx, cz, false);
                processed += 1;
            } else {
                not_ready.push_back((cx, cz));
            }
        }
        let mut still_forced = unchecked;
        still_forced.append(&mut not_ready);

        // Then new positions: loaded ones are cached directly, the rest get a force ticket.
        let mut started = Vec::new();
        let mut in_flight = still_forced.len();
        loop {
            if processed >= limits.chunks_per_tick || !has_time() {
                saturated = true;
                break;
            }
            let Some(position) = self
                .pregen
                .lock()
                .ok()
                .and_then(|mut jobs| jobs.front_mut()?.pending.pop_front())
            else {
                break;
            };
            let (cx, cz) = position;
            if let Some(chunk) = world.get_chunk(cx, cz) {
                if caches_world(&key) {
                    xaero::capture_hook(&world.get_dimension(), cx, cz, &chunk);
                }
                if mode != PregenMode::ChunkOnly {
                    self.cache_pregen_column(&chunk, &key, &dimension, cx, cz);
                }
                processed += 1;
            } else if in_flight < generation_limit {
                world.set_chunk_force_loaded(cx, cz, true);
                started.push(position);
                in_flight += 1;
            } else {
                if let Ok(mut jobs) = self.pregen.lock()
                    && let Some(job) = jobs.front_mut()
                {
                    job.pending.push_front(position);
                }
                saturated = true;
                break;
            }
        }

        let interval = std::time::Duration::from_secs(self.config.progress_report_interval_seconds);
        let mut report = None;
        let finished = self.pregen.lock().ok().and_then(|mut jobs| {
            let job = jobs.front_mut()?;
            if job.world != key {
                return None;
            }
            job.forced = still_forced;
            job.forced.extend(started);
            job.done += processed;
            let since_report = job.last_report.elapsed();
            if since_report >= interval {
                let cps = (job.done - job.done_at_last_report) as f64 / since_report.as_secs_f64();
                let average_cps = job.done as f64 / job.started.elapsed().as_secs_f64().max(0.001);
                let remaining = job.total.saturating_sub(job.done);
                report = Some(format!(
                    "[LOD] {cps:.1} chunks/s | {}/{} ({:.1}%) | ETA {} | {} generating | MSPT {:.1} | x{:.2}",
                    job.done,
                    job.total,
                    job.done as f64 * 100.0 / job.total.max(1) as f64,
                    format_duration(remaining as f64 / average_cps),
                    job.forced.len(),
                    limits.mspt,
                    limits.scale,
                ));
                job.last_report = std::time::Instant::now();
                job.done_at_last_report = job.done;
            }
            if job.pending.is_empty() && job.forced.is_empty() {
                jobs.pop_front()
            } else {
                None
            }
        });
        if let Some(report) = report {
            broadcast_to_ops(server, &report);
        }
        if let Some(job) = finished {
            let seconds = job.started.elapsed().as_secs_f64();
            if job.mode != PregenMode::LodOnly
                && let Err(error) = world.save().await
            {
                warn!(dimension = %job.dimension, %error, "Voxy LOD pre-generation completed, but world chunk save failed");
            }
            broadcast_to_ops(
                server,
                &format!(
                    "[LOD] Done: {} chunks in {} ({:.1} chunks/s), world saved",
                    job.done,
                    format_duration(seconds),
                    job.done as f64 / seconds.max(0.001),
                ),
            );
        }
        saturated
    }

    /// Writes a chunk's column to the LOD cache.
    fn cache_pregen_column(
        &self,
        chunk: &pumpkin_plugin_api::world::Chunk,
        key: &str,
        dimension: &str,
        cx: i32,
        cz: i32,
    ) {
        if !caches_world(key) {
            return;
        }
        let Some(sections) = read_column(chunk) else {
            warn!(chunk_x = cx, chunk_z = cz, "Could not read Voxy VSS chunk");
            return;
        };
        let Some(encoded) = encode_sections(&sections) else {
            warn!(
                chunk_x = cx,
                chunk_z = cz,
                "Could not serialize Voxy VSS chunk"
            );
            return;
        };
        let Some(column) = serialize_column(&encoded, dimension, cx, cz, CACHED_PROTOCOL) else {
            warn!(
                chunk_x = cx,
                chunk_z = cz,
                "Could not serialize Voxy VSS chunk"
            );
            return;
        };
        let path = lod_cache_path(&self.cache_dir, key, self.config.data_version, cx, cz);
        save_column(&path, &column);
    }

    fn pregen_forced_count(&self) -> usize {
        self.pregen
            .lock()
            .map_or(0, |jobs| jobs.front().map_or(0, |job| job.forced.len()))
    }

    fn release_session_ticket(&self, name: &str, position: (i32, i32)) -> bool {
        self.sessions.lock().ok().is_some_and(|mut sessions| {
            sessions.get_mut(name).is_some_and(|session| {
                session.forced_queue.retain(|pending| *pending != position);
                session.forced.remove(&position)
            })
        })
    }

    /// Keeps a force-loaded position on the list of chunks to look at.
    fn poll_again(&self, name: &str, position: (i32, i32)) {
        if let Ok(mut sessions) = self.sessions.lock()
            && let Some(session) = sessions.get_mut(name)
        {
            session.forced_queue.push_back(position);
        }
    }

    /// Puts a position back in the player's queue, at the front when it should be retried first.
    fn requeue(&self, name: &str, position: (i32, i32), front: bool) {
        if let Ok(mut sessions) = self.sessions.lock()
            && let Some(session) = sessions.get_mut(name)
            && session.queued.insert(position)
        {
            if front {
                session.queue.push_front(position);
            } else {
                session.queue.push_back(position);
            }
        }
    }
}

thread_local! {
    static CREATED_CACHE_DIRS: std::cell::RefCell<HashSet<PathBuf>> = std::cell::RefCell::new(HashSet::new());
}

thread_local! {
    /// Open handles to cache directories. `None` marks a directory that could not be opened.
    static CACHE_DIR_HANDLES: std::cell::RefCell<HashMap<PathBuf, Option<fs::File>>> =
        std::cell::RefCell::new(HashMap::new());
}

/// Writes a file through a cached handle to its directory. `fs::write` resolves every path
/// component on the host for each file, which made writing the cache slower than serializing it.
/// Returns false when the caller should fall back to `fs::write`.
fn write_in_cached_dir(path: &Path, data: &[u8]) -> bool {
    let (Some(parent), Some(name)) = (
        path.parent(),
        path.file_name()
            .and_then(|name| CString::new(name.as_encoded_bytes()).ok()),
    ) else {
        return false;
    };
    CACHE_DIR_HANDLES.with_borrow_mut(|dirs| {
        let dir = dirs
            .entry(parent.to_path_buf())
            .or_insert_with(|| fs::File::open(parent).ok());
        let Some(dir) = dir else {
            return false;
        };
        create_at(dir, &name).is_some_and(|mut file| file.write_all(data).is_ok())
    })
}

/// Creates or empties the file `name` in an open directory.
fn create_at(dir: &fs::File, name: &CStr) -> Option<fs::File> {
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC;
    let mode: libc::c_int = 0o644;
    // SAFETY: `name` is a C string and `dir` an open descriptor, both alive during the call.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) };
    // SAFETY: `openat` just returned this descriptor and nothing else owns it.
    (fd >= 0).then(|| unsafe { fs::File::from_raw_fd(fd) })
}

fn save_column(cache_path: &Path, column: &[u8]) {
    if let Some(parent) = cache_path.parent()
        && !CREATED_CACHE_DIRS.with_borrow(|dirs| dirs.contains(parent))
    {
        match fs::create_dir_all(parent) {
            Ok(()) => CREATED_CACHE_DIRS.with_borrow_mut(|dirs| {
                dirs.insert(parent.to_path_buf());
            }),
            Err(error) => {
                warn!(path = %parent.display(), %error, "Could not create Voxy LOD cache directory");
            }
        }
    }
    if write_in_cached_dir(cache_path, column) {
        return;
    }
    let mut result = fs::write(cache_path, column);
    // The cache folder can be removed while the server runs: make it again and retry once.
    if result.is_err()
        && let Some(parent) = cache_path.parent()
    {
        CREATED_CACHE_DIRS.with_borrow_mut(|dirs| dirs.remove(parent));
        CACHE_DIR_HANDLES.with_borrow_mut(|dirs| dirs.remove(parent));
        result = fs::create_dir_all(parent).and_then(|()| fs::write(cache_path, column));
    }
    if let Err(error) = result {
        warn!(path = %cache_path.display(), %error, "Could not save Voxy LOD column");
    } else {
        debug!(path = %cache_path.display(), "Saved Voxy LOD column");
    }
}

fn lod_cache_path(
    cache_dir: &PathBuf,
    world_key: &str,
    data_version: i32,
    cx: i32,
    cz: i32,
) -> PathBuf {
    let world_key = world_key
        .replace(':', "_")
        .replace('/', "_")
        .replace('\\', "_");
    cache_dir
        .join(format!("v{CACHED_PROTOCOL}-data{data_version}-r2"))
        .join(world_key)
        .join(format!("{cx}_{cz}.vss"))
}

/// One chunk section as read from the host, shared by every protocol's serializer.
struct SectionData {
    y: i32,
    states: Vec<u16>,
    biomes: Vec<Biome>,
    block_light: Option<Vec<u8>>,
    sky_light: Option<Vec<u8>>,
    non_air: i16,
    liquid: i16,
}

const UNKNOWN_PALETTE_INDEX: u32 = u32::MAX;

thread_local! {
    // Block states and biomes are fixed for the server's lifetime, so their lookups are cached
    // across columns instead of asking the host again.
    static LIQUID_STATES: std::cell::RefCell<HashMap<u16, bool>> = std::cell::RefCell::new(HashMap::new());
    static STATE_IDENTITIES: std::cell::RefCell<HashMap<u16, String>> = std::cell::RefCell::new(HashMap::new());
    static BIOME_IDENTITIES: std::cell::RefCell<HashMap<u16, String>> = std::cell::RefCell::new(HashMap::new());
    // Value -> palette index scratch table; entries are reset to UNKNOWN_PALETTE_INDEX after each use.
    static PALETTE_SCRATCH: std::cell::RefCell<Vec<u32>> =
        std::cell::RefCell::new(vec![UNKNOWN_PALETTE_INDEX; usize::from(u16::MAX) + 1]);
}

/// Reads every non-empty section of a chunk with one set of host calls.
fn read_column(chunk: &pumpkin_plugin_api::world::Chunk) -> Option<Vec<SectionData>> {
    let (first_section, last_section) = chunk.get_section_y_range();
    let mut sections = Vec::new();
    LIQUID_STATES.with_borrow_mut(|liquid_states| {
        for section_y in first_section..=last_section {
            let states = chunk.get_block_state_ids(section_y);
            if states.len() != 4096 {
                return None;
            }
            let (block_light, sky_light) = chunk.get_light_data(section_y);
            let mut non_air = 0_i16;
            let mut liquid = 0_i16;
            let mut previous = (0_u16, false);
            for &state in &states {
                if state == 0 {
                    continue;
                }
                non_air += 1;
                let is_liquid = if state == previous.0 {
                    previous.1
                } else {
                    let is_liquid = *liquid_states.entry(state).or_insert_with(|| {
                        pumpkin_plugin_api::wit::pumpkin::plugin::world::BlockState::from_id(state)
                            .is_some_and(|state| state.is_liquid)
                    });
                    previous = (state, is_liquid);
                    is_liquid
                };
                if is_liquid {
                    liquid += 1;
                }
            }
            if non_air == 0 && block_light.is_none() && sky_light.is_none() {
                continue;
            }
            let biomes = chunk.get_biomes(section_y);
            if biomes.len() != 64 {
                return None;
            }
            sections.push(SectionData {
                y: section_y,
                states,
                biomes,
                block_light,
                sky_light,
                non_air,
                liquid,
            });
        }
        Some(sections)
    })
}

/// Builds a palette in first-occurrence order and the per-value palette indices.
fn build_palette(
    values: impl Iterator<Item = u16>,
    palette: &mut Vec<u16>,
    remapped: &mut Vec<u32>,
) {
    palette.clear();
    remapped.clear();
    PALETTE_SCRATCH.with_borrow_mut(|scratch| {
        for value in values {
            let slot = &mut scratch[usize::from(value)];
            if *slot == UNKNOWN_PALETTE_INDEX {
                *slot = palette.len() as u32;
                palette.push(value);
            }
            remapped.push(*slot);
        }
        for value in palette.iter() {
            scratch[usize::from(*value)] = UNKNOWN_PALETTE_INDEX;
        }
    });
}

/// A section's block palette and packed indices; identical for both protocols unless v18
/// falls back to direct mode.
struct EncodedSection<'a> {
    data: &'a SectionData,
    palette: Vec<u16>,
    remapped: Vec<u32>,
    bits: u8,
    packed: Vec<u8>,
    packed_longs: usize,
}

fn encode_sections(sections: &[SectionData]) -> Option<Vec<EncodedSection<'_>>> {
    let mut encoded = Vec::with_capacity(sections.len());
    for data in sections {
        let mut palette = Vec::new();
        let mut remapped = Vec::with_capacity(4096);
        build_palette(data.states.iter().copied(), &mut palette, &mut remapped);
        let bits = palette_bits(palette.len(), true)?;
        let mut packed = Vec::with_capacity(4096 * usize::from(bits) / 8 + 8);
        let packed_longs = pack_indices_be(&remapped, bits, &mut packed)?;
        encoded.push(EncodedSection {
            data,
            palette,
            remapped,
            bits,
            packed,
            packed_longs,
        });
    }
    Some(encoded)
}

fn serialize_column(
    sections: &[EncodedSection<'_>],
    dimension: &str,
    cx: i32,
    cz: i32,
    version: i32,
) -> Option<Vec<u8>> {
    let mut dictionary = IdentityDictionary::default();
    let mut biome_palette = Vec::new();
    let mut biome_remapped = Vec::with_capacity(64);
    let mut global_palette = Vec::new();
    let mut body = Vec::with_capacity(sections.len() * 4096 + 1024);
    for section in sections {
        let data = section.data;
        body.push(data.y as u8);
        if version == PROTOCOL_V20 {
            // The 1.21.11 native section header folds fluid blocks into this count.
            body.extend_from_slice(&data.non_air.saturating_add(data.liquid).to_be_bytes());
            body.extend_from_slice(&0_i16.to_be_bytes());
            global_palette.clear();
            STATE_IDENTITIES.with_borrow_mut(|identities| {
                for &state in &section.palette {
                    let identity = match identities.get(&state) {
                        Some(identity) => identity,
                        None => {
                            let identity = block_state_identity(state)?;
                            identities.entry(state).or_insert(identity)
                        }
                    };
                    global_palette.push(dictionary.index(identity)?);
                }
                Some(())
            })?;
            write_palette_header(&mut body, section.bits, &global_palette)?;
            body.extend_from_slice(&section.packed);
        } else {
            body.extend_from_slice(&data.non_air.to_be_bytes());
            if section.palette.len() > 256 {
                // Direct mode stores raw state ids instead of palette indices.
                const DIRECT_BITS: u8 = 15;
                body.push(DIRECT_BITS);
                let raw: Vec<u32> = section
                    .remapped
                    .iter()
                    .map(|index| u32::from(section.palette[*index as usize]))
                    .collect();
                let mut packed = Vec::new();
                let longs = pack_indices_be(&raw, DIRECT_BITS, &mut packed)?;
                write_varint(&mut body, longs as i32);
                body.extend_from_slice(&packed);
            } else {
                write_palette_header(&mut body, section.bits, &section.palette)?;
                write_varint(&mut body, section.packed_longs as i32);
                body.extend_from_slice(&section.packed);
            }
        }

        build_palette(
            data.biomes.iter().map(|biome| *biome as u16),
            &mut biome_palette,
            &mut biome_remapped,
        );
        let biome_bits = palette_bits(biome_palette.len(), false)?;
        if version == PROTOCOL_V20 {
            global_palette.clear();
            BIOME_IDENTITIES.with_borrow_mut(|identities| {
                for &id in &biome_palette {
                    let identity = match identities.get(&id) {
                        Some(identity) => identity,
                        None => {
                            let biome = data.biomes.iter().find(|biome| **biome as u16 == id)?;
                            identities.entry(id).or_insert(biome_identity(*biome))
                        }
                    };
                    global_palette.push(dictionary.index(identity)?);
                }
                Some(())
            })?;
            write_palette_header(&mut body, biome_bits, &global_palette)?;
            pack_indices_be(&biome_remapped, biome_bits, &mut body)?;
        } else {
            write_palette_header(&mut body, biome_bits, &biome_palette)?;
            let mut packed = Vec::with_capacity(64);
            let longs = pack_indices_be(&biome_remapped, biome_bits, &mut packed)?;
            write_varint(&mut body, longs as i32);
            body.extend_from_slice(&packed);
        }
        write_light_layer(&mut body, data.block_light.as_deref())?;
        write_light_layer(&mut body, data.sky_light.as_deref())?;
    }

    let mut header = Vec::new();
    if version == PROTOCOL_V20 {
        write_varint(&mut header, dictionary.entries.len() as i32);
        for identity in &dictionary.entries {
            write_string(&mut header, identity);
        }
    }
    write_varint(&mut header, sections.len() as i32);

    let mut payload = Vec::with_capacity(header.len() + body.len() + 64);
    payload.extend_from_slice(&cx.to_be_bytes());
    payload.extend_from_slice(&cz.to_be_bytes());
    write_string(&mut payload, dimension);
    payload.extend_from_slice(&now_seconds().to_be_bytes());
    payload.push(0);
    if version == PROTOCOL_V20 {
        payload.push(0); // Raw v20 section body
    }
    write_varint(&mut payload, (header.len() + body.len()) as i32);
    payload.extend_from_slice(&header);
    payload.extend_from_slice(&body);
    Some(payload)
}

fn write_light_layer(out: &mut Vec<u8>, light: Option<&[u8]>) -> Option<()> {
    match light {
        Some(data) if data.len() == 2048 => {
            out.push(1);
            out.extend_from_slice(data);
        }
        Some(_) => return None,
        None => out.push(0),
    }
    Some(())
}

#[derive(Default)]
struct IdentityDictionary {
    entries: Vec<String>,
    indices: HashMap<String, u32>,
}

impl IdentityDictionary {
    fn index(&mut self, identity: &str) -> Option<u32> {
        if let Some(index) = self.indices.get(identity) {
            return Some(*index);
        }
        let index = self.entries.len().try_into().ok()?;
        self.indices.insert(identity.to_owned(), index);
        self.entries.push(identity.to_owned());
        Some(index)
    }
}

/// Writes the bits-per-entry byte and the palette (a single value when `bits` is 0).
fn write_palette_header<T: Copy + TryInto<i32>>(
    out: &mut Vec<u8>,
    bits: u8,
    palette: &[T],
) -> Option<()> {
    out.push(bits);
    if bits == 0 {
        write_varint(out, (*palette.first()?).try_into().ok()?);
    } else {
        write_varint(out, palette.len() as i32);
        for value in palette {
            write_varint(out, (*value).try_into().ok()?);
        }
    }
    Some(())
}

/// Packs indices into big-endian longs appended to `out`, returning the number of longs.
fn pack_indices_be(values: &[u32], bits: u8, out: &mut Vec<u8>) -> Option<usize> {
    if bits == 0 {
        return values.iter().all(|value| *value == 0).then_some(0);
    }
    let values_per_long = 64 / usize::from(bits);
    let mask = (1_u32 << bits) - 1;
    let mut longs = 0;
    for chunk in values.chunks(values_per_long) {
        let mut word = 0_u64;
        for (index, value) in chunk.iter().copied().enumerate() {
            if value > mask {
                return None;
            }
            word |= u64::from(value) << (index * usize::from(bits));
        }
        out.extend_from_slice(&word.to_be_bytes());
        longs += 1;
    }
    Some(longs)
}

fn block_state_identity(state_id: u16) -> Option<String> {
    use pumpkin_plugin_api::wit::pumpkin::plugin::world::BlockState;

    let state = BlockState::from_id(state_id)?;
    let mut properties = state.get_properties();
    properties.sort_unstable();
    let mut identity = if state.block_name.contains(':') {
        state.block_name
    } else {
        format!("minecraft:{}", state.block_name)
    };
    if !properties.is_empty() {
        identity.push('[');
        for (index, (name, value)) in properties.into_iter().enumerate() {
            if index > 0 {
                identity.push(',');
            }
            identity.push_str(&name);
            identity.push('=');
            identity.push_str(&value);
        }
        identity.push(']');
    }
    Some(identity)
}

pub(crate) fn biome_identity(biome: Biome) -> String {
    let debug = format!("{biome:?}");
    // The bindings print enums with their type name, as in `Biome::DeepOcean`
    let name = debug.rsplit("::").next().unwrap_or_default();
    let mut result = String::from("minecraft:");
    for (index, character) in name.chars().enumerate() {
        if character.is_ascii_uppercase() {
            if index > 0 {
                result.push('_');
            }
            result.push(character.to_ascii_lowercase());
        } else {
            result.push(character);
        }
    }
    result
}

/// Columns cached by earlier versions name their biomes `minecraft:biome::_deep_ocean`, which
/// clients draw as plains.
fn repair_biome_names(column: Vec<u8>) -> Vec<u8> {
    with_repaired_biome_names(&column).unwrap_or(column)
}

/// `None` when there is nothing to repair.
fn with_repaired_biome_names(column: &[u8]) -> Option<Vec<u8>> {
    const WRONG_PREFIX: &[u8] = b"minecraft:biome::_";
    const TIMESTAMP_AND_FLAGS: usize = size_of::<i64>() + 2;

    let (dimension_length, offset) = read_varint(column, 2 * size_of::<i32>())?;
    let body_length_at =
        offset.checked_add(usize::try_from(dimension_length).ok()?)? + TIMESTAMP_AND_FLAGS;
    let (_, body_at) = read_varint(column, body_length_at)?;
    let (count, mut offset) = read_varint(column, body_at)?;
    let mut dictionary = Vec::new();
    write_varint(&mut dictionary, count);
    let mut repaired = false;
    for _ in 0..count {
        let (length, start) = read_varint(column, offset)?;
        offset = start.checked_add(usize::try_from(length).ok()?)?;
        let identity = column.get(start..offset)?;
        if let Some(name) = identity.strip_prefix(WRONG_PREFIX) {
            repaired = true;
            write_string(
                &mut dictionary,
                &format!("minecraft:{}", std::str::from_utf8(name).ok()?),
            );
        } else {
            write_varint(&mut dictionary, length);
            dictionary.extend_from_slice(identity);
        }
    }
    if !repaired {
        return None;
    }
    let sections = &column[offset..];
    let mut result = Vec::with_capacity(column.len());
    result.extend_from_slice(&column[..body_length_at]);
    write_varint(&mut result, (dictionary.len() + sections.len()) as i32);
    result.extend_from_slice(&dictionary);
    result.extend_from_slice(sections);
    Some(result)
}

fn palette_bits(size: usize, blocks: bool) -> Option<u8> {
    if size <= 1 {
        return Some(0);
    }
    let bits = usize::BITS - (size - 1).leading_zeros();
    Some(if blocks {
        bits.clamp(4, 12) as u8
    } else {
        u8::try_from(bits).ok().filter(|bits| *bits <= 6)?
    })
}

fn decode_requests(data: &[u8], max_requests: usize) -> Option<Vec<(i32, i32)>> {
    let (count, mut offset) = read_varint(data, 0)?;
    let count = usize::try_from(count).ok()?;
    if count > max_requests || data.len() != offset.checked_add(count.checked_mul(16)?)? {
        return None;
    }
    let mut requests = Vec::with_capacity(count);
    for _ in 0..count {
        let packed = i64::from_be_bytes(data.get(offset..offset + 8)?.try_into().ok()?);
        offset += 16;
        requests.push(((packed >> 32) as i32, packed as i32));
    }
    Some(requests)
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

/// Chunks whose blocks changed since the last refresh, by `world_key`.
#[derive(Clone, Default)]
struct ChangedChunks(Arc<Mutex<HashMap<String, HashSet<(i32, i32)>>>>);

impl ChangedChunks {
    fn insert(&self, key: String, chunks: impl IntoIterator<Item = (i32, i32)>) {
        if let Ok(mut changed) = self.0.lock() {
            changed.entry(key).or_default().extend(chunks);
        }
    }

    fn take(&self) -> Vec<(String, (i32, i32))> {
        let changed = self
            .0
            .lock()
            .map(|mut changed| std::mem::take(&mut *changed))
            .unwrap_or_default();
        changed
            .into_iter()
            .flat_map(|(key, chunks)| chunks.into_iter().map(move |chunk| (key.clone(), chunk)))
            .collect()
    }
}

struct ChangeHandler(ChangedChunks);

impl ChangeHandler {
    fn mark(
        &self,
        server: &Server,
        world: &pumpkin_plugin_api::world::World,
        blocks: impl IntoIterator<Item = BlockPos>,
    ) {
        let chunks = blocks
            .into_iter()
            .map(|pos| (pos.x.div_euclid(16), pos.z.div_euclid(16)));
        self.0.insert(world_key(server, world), chunks);
    }
}

macro_rules! mark_changes {
    ($($event_type:ty: |$event:ident| $world:expr, $blocks:expr;)*) => {$(
        impl EventHandler<$event_type> for ChangeHandler {
            async fn handle(&self, server: Server, event_ref: EventRef<'_, $event_type>) {
                if let Ok($event) = event_ref.get()
                    && !$event.cancelled
                {
                    self.mark(&server, &$world, $blocks);
                }
            }
        }
    )*};
}

mark_changes! {
    BlockPlaceEvent: |event| event.player.get_world(), [event.block_pos];
    BlockBreakEvent: |event| event.target_world, [event.block_pos];
    BlockExplodeEvent: |event| event.target_world, event.affected_blocks;
    EntityExplodeEvent: |event| event.target_world, event.affected_blocks;
    PlayerBucketEmptyEvent: |event| event.target_world, [event.block_pos];
    PlayerBucketFillEvent: |event| event.target_world, [event.block_pos];
}

struct LeaveHandler {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
}

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let session = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut sessions| sessions.remove(&event.player.get_name()));
        if let Some(Session {
            forced,
            world: Some(key),
            ..
        }) = session
            && !forced.is_empty()
        {
            release_tickets(&server, &key, forced);
        }
    }
}

fn decode_handshake(data: &[u8]) -> Option<(i32, i32)> {
    let (version, offset) = read_varint(data, 0)?;
    let (capabilities, end) = read_varint(data, offset)?;
    (end == data.len()).then_some((version, capabilities))
}

fn read_varint(data: &[u8], mut offset: usize) -> Option<(i32, usize)> {
    let mut result = 0_u32;
    for shift in (0..35).step_by(7) {
        let byte = *data.get(offset)?;
        offset += 1;
        result |= u32::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some((result as i32, offset));
        }
    }
    None
}

fn write_varint(out: &mut Vec<u8>, mut value: i32) {
    loop {
        if value & !0x7f == 0 {
            out.push(value as u8);
            break;
        }
        out.push((value & 0x7f | 0x80) as u8);
        value = ((value as u32) >> 7) as i32;
    }
}

fn write_string(out: &mut Vec<u8>, value: &str) {
    write_varint(out, value.len() as i32);
    out.extend_from_slice(value.as_bytes());
}

pumpkin_plugin_api::register_plugin!(VoxyVssPlugin);
