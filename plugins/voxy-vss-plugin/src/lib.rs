use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Server,
    command::{Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, StringType},
    commands::CommandHandler,
    events::{
        EventData, EventHandler, EventPriority, PlayerCustomPayloadEvent, PlayerLeaveEvent,
        ServerTickEndEvent,
    },
};
use tracing::{debug, info, warn};

const HANDSHAKE: &str = "lss:handshake_c2s";
const REQUEST: &str = "lss:batch_chunk_req";
const SESSION_CONFIG: &str = "lss:session_config";
const VOXEL_COLUMN: &str = "lss:voxel_column";
const PROTOCOL_V18: i32 = 18;
const PROTOCOL_V20: i32 = 20;
const MAX_REQUESTS_PER_PACKET: usize = 1024;
const DEFAULT_MAX_CHUNKS_PER_TICK: usize = 64;
const DEFAULT_MAX_PENDING_PER_PLAYER: usize = 30_000;
const DEFAULT_BYTES_PER_SECOND_PER_PLAYER: u64 = 48 * 1024 * 1024;
const MAX_PREGEN_RADIUS_CHUNKS: i32 = 120;

struct VoxyVssPlugin {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    global_rate: Arc<Mutex<GlobalRate>>,
}

struct GlobalRate {
    bytes_sent_window: u64,
    window_started: Instant,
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
        ..config
    }
}

struct Session {
    protocol: i32,
    queue: VecDeque<(i32, i32)>,
    queued: HashSet<(i32, i32)>,
    forced: HashSet<(i32, i32)>,
    forced_queue: VecDeque<(i32, i32)>,
    pre_generate_queue: VecDeque<(i32, i32)>,
    pre_generate: HashSet<(i32, i32)>,
    bytes_sent_window: u64,
    window_started: Instant,
}

impl Plugin for VoxyVssPlugin {
    fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            global_rate: Arc::new(Mutex::new(GlobalRate {
                bytes_sent_window: 0,
                window_started: Instant::now(),
            })),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "pumpkin-voxy-vss".into(),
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

    fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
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
        )?;
        context.register_event_handler(
            LeaveHandler {
                sessions: Arc::clone(&self.sessions),
            },
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler(
            TickHandler {
                sessions: Arc::clone(&self.sessions),
                config: Arc::clone(&config),
                global_rate: Arc::clone(&self.global_rate),
                cache_dir,
            },
            EventPriority::Normal,
            false,
        )?;
        register_pregen_command(&context, Arc::clone(&self.sessions), Arc::clone(&config));
        info!(
            config_path = "plugins/data/pumpkin-voxy-vss/vss-server-config.json",
            enabled = config.enabled,
            lod_distance_chunks = config.lod_distance_chunks,
            max_chunks_per_tick = config.max_chunks_per_tick,
            max_pending_chunks_per_player = config.max_pending_chunks_per_player,
            enable_chunk_generation = config.enable_chunk_generation,
            generation_concurrency_limit_per_player =
                config.generation_concurrency_limit_per_player,
            "Voxy VSS plugin loaded"
        );
        Ok(())
    }

    fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        info!("Voxy VSS plugin unloaded");
        Ok(())
    }
}

fn register_pregen_command(
    context: &Context,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    config: Arc<VssConfig>,
) {
    let radius = CommandNode::argument(
        "radius".into(),
        &ArgumentType::Integer((Some(1), Some(MAX_PREGEN_RADIUS_CHUNKS))),
    );
    let radius = radius.execute(PregenCommandHandler {
        sessions: Arc::clone(&sessions),
        config: Arc::clone(&config),
    });
    let z = CommandNode::argument("z".into(), &ArgumentType::String(StringType::SingleWord));
    let z = z.then(radius);
    let x = CommandNode::argument("x".into(), &ArgumentType::String(StringType::SingleWord));
    let x = x.then(z);
    let pregen = CommandNode::literal("pregen".into());
    let pregen = pregen.then(x);
    let description = "Generate and cache a circular Voxy LOD area";
    let legacy = Command::new(&["voxy".into()], description);
    context.register_command(legacy.then(pregen), "");

    let radius = CommandNode::argument(
        "radius".into(),
        &ArgumentType::Integer((Some(1), Some(MAX_PREGEN_RADIUS_CHUNKS))),
    );
    let radius = radius.execute(PregenCommandHandler { sessions, config });
    let z = CommandNode::argument("z".into(), &ArgumentType::String(StringType::SingleWord));
    let z = z.then(radius);
    let x = CommandNode::argument("x".into(), &ArgumentType::String(StringType::SingleWord));
    let x = x.then(z);
    let direct = Command::new(&["pregen".into()], description);
    context.register_command(direct.then(x), "");
}

struct PregenCommandHandler {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    config: Arc<VssConfig>,
}

impl CommandHandler for PregenCommandHandler {
    fn handle(
        &self,
        sender: CommandSender,
        _server: Server,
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
        if !self.config.enable_chunk_generation {
            sender.send_error(text(
                "Voxy chunk generation is disabled in the plugin config.",
            ));
            return Ok(0);
        }
        let Some(player) = sender.as_player() else {
            sender.send_error(text(
                "Run this command in-game as a Java player with Voxy connected.",
            ));
            return Ok(0);
        };
        let parse_arg = |key| match args.get_value(key) {
            Arg::Simple(value) => value.parse::<i32>().ok(),
            Arg::Num(Ok(pumpkin_plugin_api::command_wit::Number::Int32(value))) => Some(value),
            _ => None,
        };
        let (Some(x), Some(z), Some(radius)) =
            (parse_arg("x"), parse_arg("z"), parse_arg("radius"))
        else {
            sender.send_error(text(
                "Usage: /pregen <block-x> <block-z> <radius-in-chunks>",
            ));
            return Ok(0);
        };
        if !(1..=MAX_PREGEN_RADIUS_CHUNKS).contains(&radius) {
            sender.send_error(text("Radius must be between 1 and 120 chunks."));
            return Ok(0);
        }
        let player_name = player.get_name();
        let center = (x.div_euclid(16), z.div_euclid(16));
        let mut positions = Vec::new();
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                if i64::from(dx) * i64::from(dx) + i64::from(dz) * i64::from(dz)
                    <= i64::from(radius) * i64::from(radius)
                {
                    positions.push((center.0.saturating_add(dx), center.1.saturating_add(dz)));
                }
            }
        }
        let queued = positions.len();
        let mut sessions = match self.sessions.lock() {
            Ok(sessions) => sessions,
            Err(_) => {
                sender.send_error(text("Voxy session state is unavailable."));
                return Ok(0);
            }
        };
        let Some(session) = sessions.get_mut(&player_name) else {
            sender.send_error(text(
                "Connect with Voxy first so the generated LODs can be streamed.",
            ));
            return Ok(0);
        };
        let pending = session
            .pre_generate
            .len()
            .saturating_add(session.queue.len());
        if pending.saturating_add(queued) > self.config.max_pending_chunks_per_player {
            sender.send_error(text(
                "Pregen area exceeds the configured pending chunk limit.",
            ));
            return Ok(0);
        }
        for position in positions {
            if session.pre_generate.insert(position) {
                session.pre_generate_queue.push_back(position);
            }
        }
        let added = session.pre_generate.len() - pending;
        info!(player = %player_name, center_chunk_x = center.0, center_chunk_z = center.1, radius_chunks = radius, queued_chunks = added, "Queued Voxy circular pre-generation");
        sender.send_message(text(&format!(
            "Queued {added} chunks in a {radius}-chunk radius. Chunks and Voxy LOD cache will be generated and streamed in the background."
        )));
        Ok(1)
    }
}

struct CustomPayloadHandler {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    config: Arc<VssConfig>,
}

impl EventHandler<PlayerCustomPayloadEvent> for CustomPayloadHandler {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerCustomPayloadEvent>,
    ) -> EventData<PlayerCustomPayloadEvent> {
        match event.channel.as_str() {
            HANDSHAKE => {
                let Some((version, _capabilities)) = decode_handshake(&event.data) else {
                    warn!(player = %event.player.get_name(), "Ignoring malformed Voxy VSS handshake");
                    return event;
                };
                let player_name = event.player.get_name();
                info!(player = %player_name, protocol = version, "Received Voxy VSS handshake");

                if !matches!(version, PROTOCOL_V18 | PROTOCOL_V20) {
                    warn!(player = %player_name, protocol = version, "Voxy VSS protocol is unsupported; expected 18 or 20");
                    return event;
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
                            pre_generate_queue: VecDeque::new(),
                            pre_generate: HashSet::new(),
                            bytes_sent_window: 0,
                            window_started: Instant::now(),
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
                    java_player.send_custom_payload(SESSION_CONFIG, &response);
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
                        return event;
                    };
                    let (player_x, _, player_z) = event.player.get_position();
                    let request_center = (
                        (player_x.floor() as i32).div_euclid(16),
                        (player_z.floor() as i32).div_euclid(16),
                    );
                    let mut dropped = 0;
                    let mut stale_tickets = Vec::new();
                    if let Ok(mut sessions) = self.sessions.lock()
                        && let Some(session) = sessions.get_mut(&player_name)
                    {
                        let wanted: HashSet<_> = requests.iter().copied().collect();
                        stale_tickets.extend(
                            session
                                .forced
                                .iter()
                                .filter(|position| {
                                    !wanted.contains(position)
                                        && !session.pre_generate.contains(position)
                                })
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
                        for position in requests {
                            if session.forced.contains(&position) {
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
                    let world = event.player.get_world();
                    for (cx, cz) in stale_tickets {
                        world.set_chunk_force_loaded(cx, cz, false);
                    }
                }
            }
            _ => {}
        }
        event
    }
}

struct TickHandler {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    config: Arc<VssConfig>,
    global_rate: Arc<Mutex<GlobalRate>>,
    cache_dir: Arc<PathBuf>,
}

impl EventHandler<ServerTickEndEvent> for TickHandler {
    fn handle(
        &self,
        server: Server,
        event: EventData<ServerTickEndEvent>,
    ) -> EventData<ServerTickEndEvent> {
        if !self.config.enabled {
            return event;
        }
        let players: Vec<String> = self.sessions.lock().map_or_else(
            |_| Vec::new(),
            |sessions| sessions.keys().cloned().collect(),
        );
        for name in players {
            let Some(player) = server.get_player_by_name(&name) else {
                continue;
            };
            let world = player.get_world();
            let protocol = self
                .sessions
                .lock()
                .ok()
                .and_then(|sessions| sessions.get(&name).map(|session| session.protocol));
            let Some(protocol) = protocol else {
                continue;
            };
            let Some(java_player) = player.as_java() else {
                continue;
            };
            for _ in 0..self.config.max_chunks_per_tick.max(1) {
                let Some((position, pre_generating)) =
                    self.sessions.lock().ok().and_then(|mut sessions| {
                        let session = sessions.get_mut(&name)?;
                        if let Some(position) = session.forced_queue.pop_front() {
                            if session.forced.contains(&position) {
                                return Some((position, session.pre_generate.contains(&position)));
                            }
                        }
                        if let Some(position) = session.pre_generate_queue.pop_front() {
                            return Some((position, true));
                        }
                        let position = session.queue.pop_front()?;
                        session.queued.remove(&position);
                        Some((position, session.pre_generate.contains(&position)))
                    })
                else {
                    break;
                };
                let (cx, cz) = position;
                let Some(chunk) = world.get_chunk(cx, cz) else {
                    if self.config.enable_chunk_generation {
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
                                    session.forced.len()
                                        < self.config.generation_concurrency_limit_per_player,
                                    forced_count < self.config.generation_concurrency_limit_global,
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
                            if let Ok(mut sessions) = self.sessions.lock()
                                && let Some(session) = sessions.get_mut(&name)
                            {
                                session.forced_queue.push_back(position);
                            }
                        } else {
                            self.requeue_back(&name, position, pre_generating);
                            break;
                        }
                    }
                    continue;
                };
                let cache_path = lod_cache_path(
                    &self.cache_dir,
                    &world.get_dimension(),
                    protocol,
                    self.config.data_version,
                    cx,
                    cz,
                );
                let cached_column = if pre_generating {
                    None
                } else {
                    fs::read(&cache_path).ok()
                };
                let cache_hit = cached_column.is_some();
                let column = cached_column.or_else(|| {
                    let mut dictionary = IdentityDictionary::default();
                    serialize_column(&world, &chunk, cx, cz, protocol, &mut dictionary)
                });
                let Some(column) = column else {
                    warn!(
                        player = %name,
                        chunk_x = cx,
                        chunk_z = cz,
                        "Could not serialize Voxy VSS chunk"
                    );
                    let release_ticket = self
                        .sessions
                        .lock()
                        .ok()
                        .and_then(|mut sessions| {
                            sessions.get_mut(&name).map(|session| {
                                session.forced_queue.retain(|pending| *pending != position);
                                session
                                    .pre_generate_queue
                                    .retain(|pending| *pending != position);
                                session.pre_generate.remove(&position);
                                session.forced.remove(&position)
                            })
                        })
                        .unwrap_or(false);
                    if release_ticket {
                        world.set_chunk_force_loaded(cx, cz, false);
                    }
                    continue;
                };
                if !cache_hit {
                    if let Some(parent) = cache_path.parent()
                        && let Err(error) = fs::create_dir_all(parent)
                    {
                        warn!(path = %parent.display(), %error, "Could not create Voxy LOD cache directory");
                    }
                    if let Err(error) = fs::write(&cache_path, &column) {
                        warn!(path = %cache_path.display(), %error, "Could not save Voxy LOD column");
                    } else {
                        debug!(chunk_x = cx, chunk_z = cz, path = %cache_path.display(), "Saved Voxy LOD column");
                    }
                }
                if pre_generating {
                    let (release_ticket, batch_complete) = self
                        .sessions
                        .lock()
                        .ok()
                        .and_then(|mut sessions| {
                            let session = sessions.get_mut(&name)?;
                            session.forced_queue.retain(|pending| *pending != position);
                            session
                                .pre_generate_queue
                                .retain(|pending| *pending != position);
                            session.pre_generate.remove(&position);
                            Some((
                                session.forced.remove(&position),
                                session.pre_generate.is_empty(),
                            ))
                        })
                        .unwrap_or_default();
                    if release_ticket {
                        world.set_chunk_force_loaded(cx, cz, false);
                    }
                    if batch_complete {
                        match world.save() {
                            Ok(()) => {
                                info!(player = %name, "Saved world chunks and completed Voxy LOD pre-generation")
                            }
                            Err(error) => {
                                warn!(player = %name, %error, "Voxy LOD pre-generation completed, but world chunk save failed")
                            }
                        }
                    }
                    continue;
                }
                let column_bytes = u64::try_from(column.len()).unwrap_or(u64::MAX);
                let within_rate = self.global_rate.lock().ok().is_some_and(|mut global| {
                    if global.window_started.elapsed().as_secs() >= 1 {
                        global.window_started = Instant::now();
                        global.bytes_sent_window = 0;
                    }
                    if global.bytes_sent_window.saturating_add(column_bytes)
                        > self.config.bytes_per_second_limit_global
                    {
                        self.requeue(&name, position, pre_generating);
                        return false;
                    }
                    let player_allowed = self.sessions.lock().ok().is_some_and(|mut sessions| {
                        let Some(session) = sessions.get_mut(&name) else {
                            return false;
                        };
                        if session.window_started.elapsed().as_secs() >= 1 {
                            session.window_started = Instant::now();
                            session.bytes_sent_window = 0;
                        }
                        if session.bytes_sent_window.saturating_add(column_bytes)
                            > self.config.bytes_per_second_limit_per_player
                        {
                            if pre_generating {
                                session.pre_generate_queue.push_front(position);
                            } else {
                                session.queued.insert(position);
                                session.queue.push_front(position);
                            }
                            return false;
                        }
                        session.bytes_sent_window += column_bytes;
                        session.forced_queue.retain(|pending| *pending != position);
                        session
                            .pre_generate_queue
                            .retain(|pending| *pending != position);
                        session.pre_generate.remove(&position);
                        if session.forced.remove(&position) {
                            world.set_chunk_force_loaded(cx, cz, false);
                        }
                        true
                    });
                    if player_allowed {
                        global.bytes_sent_window += column_bytes;
                    }
                    player_allowed
                });
                if within_rate {
                    java_player.send_custom_payload(VOXEL_COLUMN, &column);
                    let batch_complete = pre_generating
                        && self.sessions.lock().is_ok_and(|sessions| {
                            sessions
                                .get(&name)
                                .is_some_and(|session| session.pre_generate.is_empty())
                        });
                    if batch_complete {
                        match world.save() {
                            Ok(()) => {
                                info!(player = %name, "Saved world chunks and completed Voxy LOD pre-generation")
                            }
                            Err(error) => {
                                warn!(player = %name, %error, "Voxy LOD pre-generation completed, but world chunk save failed")
                            }
                        }
                    }
                }
            }
        }
        event
    }
}

impl TickHandler {
    fn requeue_back(&self, name: &str, position: (i32, i32), pre_generating: bool) {
        if let Ok(mut sessions) = self.sessions.lock()
            && let Some(session) = sessions.get_mut(name)
        {
            if pre_generating {
                session.pre_generate_queue.push_front(position);
            } else if session.queued.insert(position) {
                session.queue.push_back(position);
            }
        }
    }

    fn requeue(&self, name: &str, position: (i32, i32), pre_generating: bool) {
        if let Ok(mut sessions) = self.sessions.lock()
            && let Some(session) = sessions.get_mut(name)
        {
            if pre_generating {
                session.pre_generate_queue.push_front(position);
            } else if session.queued.insert(position) {
                session.queue.push_front(position);
            }
        }
    }
}

fn lod_cache_path(
    cache_dir: &PathBuf,
    dimension: &str,
    protocol: i32,
    data_version: i32,
    cx: i32,
    cz: i32,
) -> PathBuf {
    let dimension = dimension
        .replace(':', "_")
        .replace('/', "_")
        .replace('\\', "_");
    cache_dir
        .join(format!("v{protocol}-data{data_version}-r2"))
        .join(dimension)
        .join(format!("{cx}_{cz}.vss"))
}

fn serialize_column(
    world: &pumpkin_plugin_api::world::World,
    chunk: &pumpkin_plugin_api::world::Chunk,
    cx: i32,
    cz: i32,
    version: i32,
    dictionary: &mut IdentityDictionary,
) -> Option<Vec<u8>> {
    let (first_section, last_section) = chunk.get_section_y_range();
    let mut sections = Vec::new();
    let mut state_identities = HashMap::new();
    for section_y in first_section..=last_section {
        let mut block_ids = Vec::with_capacity(4096);
        let mut non_air = 0_i16;
        let mut liquid = 0_i16;
        let mut liquid_states = HashMap::new();
        let states = chunk.get_block_state_ids(section_y);
        if states.len() != 4096 {
            return None;
        }
        let (block_light, sky_light) = chunk.get_light_data(section_y);
        for state in states {
            if state != 0 {
                non_air += 1;
                let is_liquid = *liquid_states.entry(state).or_insert_with(|| {
                    pumpkin_plugin_api::wit::pumpkin::plugin::world::BlockState::from_id(state)
                        .is_some_and(|state| state.is_liquid)
                });
                if is_liquid {
                    liquid += 1;
                }
            }
            block_ids.push(u32::from(state));
        }
        if non_air == 0 && block_light.is_none() && sky_light.is_none() {
            continue;
        }
        let biomes = chunk.get_biomes(section_y);
        if biomes.len() != 64 {
            return None;
        }
        let mut section = Vec::new();
        section.push(section_y as u8);
        if version == PROTOCOL_V20 {
            // The 1.21.11 native section header folds fluid blocks into this count.
            section.extend_from_slice(&non_air.saturating_add(liquid).to_be_bytes());
            section.extend_from_slice(&0_i16.to_be_bytes());
            write_palette_v20(
                &mut section,
                &block_ids,
                true,
                dictionary,
                &mut state_identities,
            )?;
        } else {
            section.extend_from_slice(&non_air.to_be_bytes());
            write_palette_v18(&mut section, &block_ids, true)?;
        }
        let biome_ids: Vec<_> = biomes
            .into_iter()
            .map(|biome| {
                if version == PROTOCOL_V20 {
                    dictionary.index(biome_identity(&format!("{biome:?}")))
                } else {
                    Some(biome as u32)
                }
            })
            .collect::<Option<_>>()?;
        if version == PROTOCOL_V20 {
            write_palette_indices_v20(&mut section, &biome_ids)?;
        } else {
            write_palette_v18(&mut section, &biome_ids, false)?;
        }
        write_light_layer(&mut section, block_light)?;
        write_light_layer(&mut section, sky_light)?;
        sections.push(section);
    }

    let mut body = Vec::new();
    if version == PROTOCOL_V20 {
        write_varint(&mut body, dictionary.entries.len() as i32);
        for identity in &dictionary.entries {
            write_string(&mut body, identity);
        }
    }
    write_varint(&mut body, sections.len() as i32);
    for section in sections {
        body.extend_from_slice(&section);
    }

    let mut payload = Vec::with_capacity(body.len() + 64);
    payload.extend_from_slice(&cx.to_be_bytes());
    payload.extend_from_slice(&cz.to_be_bytes());
    write_string(&mut payload, &world.get_dimension());
    payload.extend_from_slice(&now_seconds().to_be_bytes());
    payload.push(0);
    if version == PROTOCOL_V20 {
        payload.push(0); // Raw v20 section body
    }
    write_varint(&mut payload, body.len() as i32);
    payload.extend_from_slice(&body);
    Some(payload)
}

fn write_light_layer(out: &mut Vec<u8>, light: Option<Vec<u8>>) -> Option<()> {
    match light {
        Some(data) if data.len() == 2048 => {
            out.push(1);
            out.extend_from_slice(&data);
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
    fn index(&mut self, identity: String) -> Option<u32> {
        if let Some(index) = self.indices.get(&identity) {
            return Some(*index);
        }
        let index = self.entries.len().try_into().ok()?;
        self.indices.insert(identity.clone(), index);
        self.entries.push(identity);
        Some(index)
    }
}

fn write_palette_v18(out: &mut Vec<u8>, values: &[u32], blocks: bool) -> Option<()> {
    let mut palette = Vec::new();
    let mut indices = HashMap::new();
    let mut remapped = Vec::with_capacity(values.len());
    for value in values {
        let index = if let Some(index) = indices.get(value) {
            *index
        } else {
            let index = u32::try_from(palette.len()).ok()?;
            indices.insert(*value, index);
            palette.push(*value);
            index
        };
        remapped.push(index);
    }
    let direct = blocks && palette.len() > 256;
    let bits = if direct {
        15
    } else {
        palette_bits(palette.len(), blocks)?
    };
    out.push(bits);
    if direct {
        remapped.clone_from_slice(values);
        palette.clear();
    } else if bits == 0 {
        write_varint(out, i32::try_from(*palette.first()?).ok()?);
    } else {
        write_varint(out, palette.len() as i32);
        for value in &palette {
            write_varint(out, i32::try_from(*value).ok()?);
        }
    }
    let packed = pack_indices(&remapped, bits)?;
    write_varint(out, packed.len() as i32);
    for value in packed {
        out.extend_from_slice(&value.to_be_bytes());
    }
    Some(())
}

fn write_palette_v20(
    out: &mut Vec<u8>,
    state_ids: &[u32],
    blocks: bool,
    dictionary: &mut IdentityDictionary,
    state_identities: &mut HashMap<u16, String>,
) -> Option<()> {
    let mut palette = Vec::new();
    let mut indices = HashMap::new();
    let mut remapped = Vec::with_capacity(state_ids.len());
    for state_id in state_ids {
        let state_id = u16::try_from(*state_id).ok()?;
        let identity = if let Some(identity) = state_identities.get(&state_id) {
            identity.clone()
        } else {
            let identity = block_state_identity(state_id)?;
            state_identities.insert(state_id, identity.clone());
            identity
        };
        let global_id = dictionary.index(identity)?;
        let local_id = if let Some(index) = indices.get(&global_id) {
            *index
        } else {
            let index = u32::try_from(palette.len()).ok()?;
            indices.insert(global_id, index);
            palette.push(global_id);
            index
        };
        remapped.push(local_id);
    }
    write_palette_body(out, &palette, &remapped, blocks)
}

fn write_palette_indices_v20(out: &mut Vec<u8>, values: &[u32]) -> Option<()> {
    let mut palette = Vec::new();
    let mut indices = HashMap::new();
    let mut remapped = Vec::with_capacity(values.len());
    for value in values {
        let index = if let Some(index) = indices.get(value) {
            *index
        } else {
            let index = u32::try_from(palette.len()).ok()?;
            indices.insert(*value, index);
            palette.push(*value);
            index
        };
        remapped.push(index);
    }
    write_palette_body(out, &palette, &remapped, false)
}

fn write_palette_body(
    out: &mut Vec<u8>,
    palette: &[u32],
    values: &[u32],
    blocks: bool,
) -> Option<()> {
    let bits = palette_bits(palette.len(), blocks)?;
    out.push(bits);
    if bits == 0 {
        write_varint(out, i32::try_from(*palette.first()?).ok()?);
    } else {
        write_varint(out, palette.len() as i32);
        for value in palette {
            write_varint(out, i32::try_from(*value).ok()?);
        }
    }
    for value in pack_indices(values, bits)? {
        out.extend_from_slice(&value.to_be_bytes());
    }
    Some(())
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

fn biome_identity(name: &str) -> String {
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

fn pack_indices(values: &[u32], bits: u8) -> Option<Vec<i64>> {
    if bits == 0 {
        return values.iter().all(|value| *value == 0).then(Vec::new);
    }
    let values_per_long = 64 / usize::from(bits);
    let mut packed = vec![0_u64; values.len().div_ceil(values_per_long)];
    let mask = (1_u32 << bits) - 1;
    for (index, value) in values.iter().copied().enumerate() {
        if value > mask {
            return None;
        }
        packed[index / values_per_long] |=
            u64::from(value) << ((index % values_per_long) * usize::from(bits));
    }
    Some(packed.into_iter().map(|value| value as i64).collect())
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

struct LeaveHandler {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
}

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerLeaveEvent>,
    ) -> EventData<PlayerLeaveEvent> {
        let forced = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut sessions| sessions.remove(&event.player.get_name()))
            .map(|session| session.forced)
            .unwrap_or_default();
        if !forced.is_empty() {
            let world = event.player.get_world();
            for (cx, cz) in forced {
                world.set_chunk_force_loaded(cx, cz, false);
            }
        }
        event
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
