//! Homes and random teleport as the survival server's fiw-warp mod does them, teleport requests
//! as its flamex-tpa mod does them, and the combat timer both share.
//!
//! The random teleport searches over several ticks while its countdown runs: it asks the server
//! to load candidate chunks and only reads blocks once a chunk is loaded, so the tick never waits
//! on chunk generation.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    Context, Dimension, Plugin, PluginMetadata, Screen, Server,
    command::{
        Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, CommandSuggestion,
        CommandSuggestions, ConsumedArgs, StringType, SuggestionRequest,
    },
    commands::{CommandHandler, CommandSuggestionHandler},
    common::{BlockPos, NamedColor, Position, RgbColor},
    events::{
        EntityDamageByEntityEvent, EventHandler, EventPriority, EventRef, InventoryClickEvent,
        InventoryCloseEvent, PlayerLeaveEvent, PlayerRespawnEvent, ServerTickEndEvent,
    },
    gui::Gui,
    item_stack::ItemStack,
    particles::Particle,
    permission,
    player::Player,
    scheduler::schedule_delayed_task,
    text::TextComponent,
    uuid::Uuid,
    wit::pumpkin::plugin::sounds::{Sound, SoundCategory},
    world::World,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

const PLUGIN_NAME: &str = "pumpkin-rtp-homes";
const TICKS_PER_SECOND: u64 = 20;
/// `#8c2dc7`, the network's accent colour.
const ACCENT_COLOR: u32 = 9_186_759;
/// fiw-warp `TeleportManager.MOVE_THRESHOLD_SQ`.
const MOVE_THRESHOLD_SQ: f64 = 1.0E-4;
const COLUMNS_PER_CHUNK: u32 = 12;
const HOME_NAME_MAX: usize = 32;
const MENU_SIZE: u32 = 27;
/// Roles whose glyph flamex-tpa puts in front of a request.
const OWNER_ROLE: &str = "pumpkin-roles:role.owner";
const ADMIN_ROLE: &str = "pumpkin-roles:role.admin";

// ---------------------------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    /// fiw-warp `warmup_seconds`, used by `/rtp`.
    warmup_seconds: u64,
    /// fiw-warp `countdown.seconds`, used by `/home`.
    home_countdown_seconds: u64,
    home_cooldown_seconds: u64,
    rtp_cooldown_seconds: u64,
    max_homes: usize,
    combat_seconds: u64,
    tpa: TpaConfig,
    rtp: RtpConfig,
    messages: Messages,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct TpaConfig {
    request_expiry_seconds: u64,
    cooldown_seconds: u64,
    countdown_seconds: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct RtpConfig {
    /// Dimension to teleport in.
    world: String,
    /// Half the side of the square around the centre: 5000 gives a 10k x 10k area.
    radius: i32,
    /// Spots closer than this to the centre (on either axis) are skipped.
    min_radius: i32,
    /// Centre of the area; the world spawn when not set.
    center_x: Option<i32>,
    center_z: Option<i32>,
    /// Chunks tried before the search gives up.
    max_attempts: u32,
    /// Chunks loaded at the same time for one search.
    parallel_chunks: usize,
    /// Give up on a chunk that doesn't load within this many ticks.
    chunk_timeout_ticks: u64,
    /// Blocks a player may never land on or in.
    unsafe_blocks: Vec<String>,
    /// Never land on top of trees.
    avoid_leaves: bool,
}

/// fiw-warp's messages, as the survival server had them configured.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Messages {
    cooldown_wait: String,
    already_pending: String,
    cancelled_moved: String,
    cancelled_damage: String,
    cancelled_attack: String,
    dimension_unavailable: String,
    teleported: String,
    rtp_no_safe_location: String,
    home_not_found: String,
    home_limit_reached: String,
    home_already_exists: String,
    home_set: String,
    home_deleted: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            warmup_seconds: 5,
            home_countdown_seconds: 5,
            home_cooldown_seconds: 0,
            rtp_cooldown_seconds: 30,
            max_homes: 2,
            combat_seconds: 10,
            tpa: TpaConfig::default(),
            rtp: RtpConfig::default(),
            messages: Messages::default(),
        }
    }
}

impl Default for TpaConfig {
    fn default() -> Self {
        Self {
            request_expiry_seconds: 60,
            cooldown_seconds: 30,
            countdown_seconds: 5,
        }
    }
}

impl Default for RtpConfig {
    fn default() -> Self {
        Self {
            world: "minecraft:overworld".into(),
            radius: 5000,
            min_radius: 0,
            center_x: None,
            center_z: None,
            max_attempts: 48,
            parallel_chunks: 4,
            chunk_timeout_ticks: 1200,
            unsafe_blocks: [
                "lava",
                "magma_block",
                "cactus",
                "fire",
                "soul_fire",
                "campfire",
                "soul_campfire",
                "sweet_berry_bush",
                "powder_snow",
                "cobweb",
                "wither_rose",
                "pointed_dripstone",
                "bubble_column",
                "nether_portal",
                "end_portal",
                "end_gateway",
                "water",
                "kelp",
                "kelp_plant",
                "seagrass",
                "tall_seagrass",
            ]
            .iter()
            .map(|name| format!("minecraft:{name}"))
            .collect(),
            avoid_leaves: true,
        }
    }
}

impl Default for Messages {
    fn default() -> Self {
        Self {
            cooldown_wait: "§cYou must wait §f{seconds}s§c before teleporting again.".into(),
            already_pending: "§cYou already have a teleport in progress.".into(),
            cancelled_moved: "§cTeleport canceled because you moved.".into(),
            cancelled_damage: "§cTeleport cancelled: you took damage.".into(),
            cancelled_attack: "§cTeleport cancelled: you attacked.".into(),
            dimension_unavailable: "§cThat destination's dimension isn't available.".into(),
            teleported: "§aTeleported to §f{label}§a.".into(),
            rtp_no_safe_location: "§cCouldn't find a safe random location. Please try again."
                .into(),
            home_not_found: "§cNo home named §f{name}§c.".into(),
            home_limit_reached: "§cYou reached the home limit (§f{max}§c).".into(),
            home_already_exists: "§cYou already have a home named §f{name}§c. Choose another name."
                .into(),
            home_set: "§aHome §f{name}§a set.".into(),
            home_deleted: "§aHome removed.".into(),
        }
    }
}

impl Config {
    fn sanitized(mut self) -> Self {
        self.rtp.radius = self.rtp.radius.clamp(16, 29_000_000);
        self.rtp.min_radius = self.rtp.min_radius.clamp(0, self.rtp.radius - 16);
        self.rtp.max_attempts = self.rtp.max_attempts.clamp(1, 1000);
        self.rtp.parallel_chunks = self.rtp.parallel_chunks.clamp(1, 16);
        self.rtp.chunk_timeout_ticks = self.rtp.chunk_timeout_ticks.clamp(20, 2400);
        // The menu has room for two homes, like fiw-warp's.
        self.max_homes = self.max_homes.clamp(1, 2);
        // The limits flamex-tpa applies to its own config.
        self.tpa.request_expiry_seconds = self.tpa.request_expiry_seconds.clamp(1, 3600);
        self.tpa.cooldown_seconds = self.tpa.cooldown_seconds.min(86_400);
        self.tpa.countdown_seconds = self.tpa.countdown_seconds.clamp(1, 30);
        // fiw-warp's `combat.seconds` limits.
        self.combat_seconds = self.combat_seconds.clamp(1, 60);
        self
    }
}

fn load_config(data_dir: &Path) -> Config {
    let path = data_dir.join("config.json");
    let config = match fs::read_to_string(&path) {
        Ok(contents) => match serde_json::from_str::<Config>(&contents) {
            Ok(config) => config,
            Err(error) => {
                warn!(path = %path.display(), %error, "Invalid RTP/homes config; using defaults");
                return Config::default();
            }
        },
        Err(_) => Config::default(),
    };
    // Write back so new options show up in existing configs.
    if let Ok(contents) = serde_json::to_string_pretty(&config)
        && let Err(error) = fs::write(&path, contents)
    {
        warn!(path = %path.display(), %error, "Could not write the RTP/homes config");
    }
    config.sanitized()
}

// ---------------------------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------------------------

/// fiw-warp's `fmt` followed by `legacyComponent`.
fn legacy(message: &str, pairs: &[(&str, &str)]) -> TextComponent {
    let mut text = message.to_string();
    for (key, value) in pairs {
        text = text.replace(&format!("{{{key}}}"), value);
    }
    TextComponent::from_legacy_string(&text)
}

fn rgb(color: u32) -> RgbColor {
    RgbColor {
        r: (color >> 16) as u8,
        g: (color >> 8) as u8,
        b: color as u8,
    }
}

fn colored(text: &str, color: NamedColor) -> TextComponent {
    TextComponent::text(text).color_named(color)
}

/// `Teleporting to <destination> in <n> second(s)`, the countdown both mods show above the hotbar.
fn countdown_text(destination: &str, seconds: u64) -> TextComponent {
    colored(
        &format!("Teleporting to {destination} in "),
        NamedColor::White,
    )
    .add_child(TextComponent::text(&seconds.to_string()).color_rgb(rgb(ACCENT_COLOR)))
    .add_child(colored(
        if seconds == 1 { " second" } else { " seconds" },
        NamedColor::White,
    ))
}

fn clear_actionbar(player: &Player) {
    player.show_actionbar(TextComponent::text(""));
}

fn tell(player: &Player, message: &str, color: NamedColor) {
    player.send_system_message(colored(message, color), false);
}

// ---------------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
struct Home {
    /// Dimension of the home.
    world: String,
    /// World folder; `None` for homes set before it was stored, which are in the main world.
    #[serde(default)]
    world_name: Option<String>,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Home,
    Rtp,
}

enum Target {
    Rtp(RtpSearch),
    Home(Home),
}

#[derive(Default)]
struct RtpSearch {
    attempts: u32,
    probes: Vec<Probe>,
    /// The plugin-made world the player asked from; empty for the main world.
    own_world: String,
    /// The world chunks were force-loaded in, to release them there.
    world: Option<World>,
    /// Rotation of the player when they asked; fiw-warp keeps it for the teleport.
    rotation: (f32, f32),
    /// The safe spot once found, and whether this plugin force-loaded its chunk.
    found: Option<(Position, (i32, i32), bool)>,
}

struct Probe {
    chunk: (i32, i32),
    started: u64,
    forced: bool,
}

/// A fiw-warp warmup (`/home`, `/rtp`).
struct Pending {
    uuid: Uuid,
    label: &'static str,
    kind: Kind,
    end_tick: u64,
    last_second: u64,
    effects_ticks: u64,
    start: Position,
    start_health: f32,
    target: Target,
}

struct TpaRequest {
    requester: Uuid,
    target: Uuid,
    requester_name: String,
    target_name: String,
    expires: u64,
}

/// A flamex-tpa countdown, keyed by the requester.
struct TpaCountdown {
    uuid: Uuid,
    target: Uuid,
    target_name: String,
    ticks_remaining: u64,
    last_shown: u64,
}

struct Combat {
    uuid: Uuid,
    until: u64,
    last_shown: u64,
}

struct OpenMenu {
    delete: bool,
    slots: Vec<(u32, String)>,
}

#[derive(Default)]
struct State {
    tick: u64,
    rng: u64,
    combat: HashMap<String, Combat>,
    pending: HashMap<String, Pending>,
    cooldowns: HashMap<(String, Kind), u64>,
    /// Requests by requester uuid.
    outgoing: HashMap<String, TpaRequest>,
    /// Requester uuid by target uuid.
    incoming: HashMap<String, String>,
    teleports: HashMap<String, TpaCountdown>,
    tpa_cooldowns: HashMap<String, u64>,
    open_menus: HashMap<String, OpenMenu>,
    homes: HashMap<String, BTreeMap<String, Home>>,
    /// Safety of block states, by state id: (passable, safe to stand on).
    block_safety: HashMap<u16, (bool, bool)>,
}

impl State {
    fn next_random(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn random_range(&mut self, min: i32, max: i32) -> i32 {
        let span = (i64::from(max) - i64::from(min) + 1) as u64;
        (i64::from(min) + (self.next_random() % span) as i64) as i32
    }

    /// Whole seconds left, rounded up, like `CombatManager.remainingSeconds`; drops an ended entry.
    fn combat_seconds(&mut self, id: &str) -> u64 {
        let Some(combat) = self.combat.get(id) else {
            return 0;
        };
        if combat.until <= self.tick {
            self.combat.remove(id);
            return 0;
        }
        seconds_ceil(combat.until - self.tick)
    }

    fn cooldown_seconds(&self, id: &str, kind: Kind) -> u64 {
        self.cooldowns
            .get(&(id.to_string(), kind))
            .and_then(|end| end.checked_sub(self.tick))
            .map_or(0, seconds_ceil)
    }

    fn remove_request(&mut self, requester_id: &str) -> Option<TpaRequest> {
        let request = self.outgoing.remove(requester_id)?;
        let target_id = request.target.to_string();
        if self.incoming.get(&target_id).map(String::as_str) == Some(requester_id) {
            self.incoming.remove(&target_id);
        }
        Some(request)
    }
}

const fn seconds_ceil(ticks: u64) -> u64 {
    ticks.div_ceil(TICKS_PER_SECOND)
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

    fn save_homes(&self, state: &State) {
        let path = self.data_dir.join("homes.json");
        match serde_json::to_string_pretty(&state.homes) {
            Ok(contents) => {
                if let Err(error) = fs::write(&path, contents) {
                    warn!(path = %path.display(), %error, "Could not save homes");
                }
            }
            Err(error) => warn!(%error, "Could not serialize homes"),
        }
    }
}

fn uuid_key(player: &Player) -> (Uuid, String) {
    let id = player.get_id();
    (id, id.to_string())
}

fn find_world(server: &Server, dimension: &str) -> Option<World> {
    let worlds = server.get_all_worlds();
    let index = worlds
        .iter()
        .position(|world| world.get_dimension() == dimension)?;
    worlds.into_iter().nth(index)
}

/// The plugin-made world the folder `name` belongs to, or an empty string for the main world.
fn survival_world_of(server: &Server, name: &str) -> String {
    let base = name
        .strip_suffix("_nether")
        .or_else(|| name.strip_suffix("_the_end"))
        .unwrap_or(name);
    if server
        .get_world_by_name("minecraft:overworld")
        .is_some_and(|main| main.get_name() == base)
    {
        String::new()
    } else {
        base.to_string()
    }
}

fn own_world(server: &Server, world: &World) -> String {
    survival_world_of(server, &world.get_name())
}

fn loaded_world(server: &Server, name: &str, dimension: &str) -> Option<World> {
    server
        .get_all_worlds()
        .into_iter()
        .find(|world| world.get_name() == name && world.get_dimension() == dimension)
}

/// A named world, loading it if nobody has been there since the server started.
async fn named_world(server: &Server, name: &str, dimension: &str) -> World {
    if let Some(world) = loaded_world(server, name, dimension) {
        return world;
    }
    let dimension = match dimension {
        "minecraft:the_nether" => Dimension::Nether,
        "minecraft:the_end" => Dimension::End,
        _ => Dimension::Overworld,
    };
    server.create_world(name.to_string(), dimension).await
}

/// The dimension random teleports of a separate survival world go to.
const RTP_DIMENSION: &str = "minecraft:overworld";

/// Survival worlds keep separate inventories, so nothing may carry a player from one into
/// another except the server selector, which swaps them.
const OTHER_WORLD: &str = "&cThat is in another world. Switch with the server selector first.";

/// The world is loaded by then: see [`load_target_worlds`].
fn rtp_world(server: &Server, config: &Config, own_world: &str) -> Option<World> {
    if !own_world.is_empty() {
        return loaded_world(server, own_world, RTP_DIMENSION);
    }
    find_world(server, &config.rtp.world).or_else(|| server.get_all_worlds().into_iter().next())
}

fn find_player(server: &Server, id: Uuid) -> Option<Player> {
    server.get_player_by_uuid(id)
}

// ---------------------------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------------------------

struct RtpHomesPlugin {
    shared: Mutex<Option<Arc<Shared>>>,
}

impl Plugin for RtpHomesPlugin {
    fn new() -> Self {
        Self {
            shared: Mutex::new(None),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: PLUGIN_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "Random teleport, homes, TPA and combat tagging".into(),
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
            warn!(path = %data_dir.display(), %error, "Could not create the plugin data folder");
        }
        let config = load_config(&data_dir);
        let homes = fs::read_to_string(data_dir.join("homes.json"))
            .ok()
            .and_then(|contents| serde_json::from_str(&contents).ok())
            .unwrap_or_default();
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0x9E37_79B9_7F4A_7C15, |time| time.as_nanos() as u64)
            | 1;
        let shared = Arc::new(Shared {
            data_dir,
            config: Mutex::new(config),
            state: Mutex::new(State {
                rng: seed,
                homes,
                ..State::default()
            }),
        });

        context.register_event_handler(
            TickHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        context.register_event_handler(
            DamageHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        context.register_event_handler(
            MenuClickHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true,
        );
        context.register_event_handler(
            MenuCloseHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        context.register_event_handler(
            LeaveHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        context.register_event_handler(
            RespawnHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        register_commands(&context, &shared).await;

        *self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(shared);
        info!("RTP, homes, TPA and combat loaded");
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        if let Some(shared) = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let state = shared.state();
            shared.save_homes(&state);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Action {
    Rtp,
    Home,
    SetHome,
    DelHome,
    Tpr,
    Tpa,
    TpDeny,
    TpCancel,
}

struct Handler {
    shared: Arc<Shared>,
    action: Action,
}

impl Handler {
    fn new(shared: &Arc<Shared>, action: Action) -> Self {
        Self {
            shared: Arc::clone(shared),
            action,
        }
    }
}

fn register_permission(context: &Context, node: &str, description: &str) {
    let permission = permission::Permission {
        node: format!("{PLUGIN_NAME}:{node}"),
        description: description.into(),
        default: permission::PermissionDefault::Allow,
        children: vec![],
    };
    if let Err(error) = context.register_permission(&permission) {
        warn!(%error, node, "Could not register a permission");
    }
}

async fn register_commands(context: &Context, shared: &Arc<Shared>) {
    let command = |names: &[&str], description: &str, node: &str, action: Action| {
        register_permission(context, node, description);
        let names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        Command::new(&names, description).execute(Handler::new(shared, action))
    };
    let home_name = |action: Action| {
        CommandNode::argument("name", &ArgumentType::String(StringType::SingleWord))
            .suggest(HomeSuggestions(Arc::clone(shared)))
            .execute(Handler::new(shared, action))
    };

    let rtp = command(&["rtp"], "Random teleport", "command.rtp", Action::Rtp);
    context
        .register_command(rtp, "command.rtp".to_string())
        .await;

    let home = command(
        &["home", "homes"],
        "Teleport to your home",
        "command.home",
        Action::Home,
    )
    .then(home_name(Action::Home));
    context
        .register_command(home, "command.home".to_string())
        .await;

    let sethome = command(
        &["sethome"],
        "Set your home",
        "command.sethome",
        Action::SetHome,
    )
    .then(home_name(Action::SetHome));
    context
        .register_command(sethome, "command.sethome".to_string())
        .await;

    let delhome = command(
        &["deletehome", "delhome"],
        "Delete a home",
        "command.delhome",
        Action::DelHome,
    );
    context
        .register_command(delhome, "command.delhome".to_string())
        .await;

    register_permission(context, "command.tpr", "Send a teleport request");
    let tpr = Command::new(&["tpr".to_string()], "Send a teleport request").then(
        CommandNode::argument("player", &ArgumentType::Players)
            .execute(Handler::new(shared, Action::Tpr)),
    );
    context
        .register_command(tpr, "command.tpr".to_string())
        .await;

    for (name, description, action) in [
        ("tpa", "Accept an incoming request", Action::Tpa),
        ("tpdeny", "Deny an incoming request", Action::TpDeny),
        ("tpcancel", "Cancel your outgoing request", Action::TpCancel),
    ] {
        let node = format!("command.{name}");
        let command = command(&[name], description, &node, action);
        context.register_command(command, node).await;
    }
}

fn string_arg(args: &ConsumedArgs, name: &str) -> Option<String> {
    match args.get_value(name) {
        // The host hands an argument that wasn't typed over as an empty string.
        Arg::Simple(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

impl CommandHandler for Handler {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        let config = self.shared.config();
        let Some(player) = sender.as_player() else {
            match self.action {
                Action::Rtp | Action::Home | Action::SetHome | Action::DelHome => {
                    sender.send_error(TextComponent::text(
                        "This command can only be used by a player.",
                    ));
                }
                _ => sender.send_error(TextComponent::translate(
                    "permissions.requires.player",
                    vec![],
                )),
            }
            return Ok(0);
        };
        let name = string_arg(&args, "name");
        let result = match self.action {
            Action::Rtp => start_rtp(&self.shared, &config, &server, &player).await,
            Action::Home => match name {
                Some(name) => start_home(&self.shared, &config, &server, &player, &name),
                None => open_home_menu(&self.shared, &player, false).await,
            },
            Action::SetHome => set_home(&self.shared, &config, &player, name.as_deref()),
            Action::DelHome => open_home_menu(&self.shared, &player, true).await,
            Action::Tpr => {
                let Arg::Players(mut targets) = args.get_value("player") else {
                    return Ok(0);
                };
                if targets.len() > 1 {
                    sender.send_error(TextComponent::translate("argument.player.toomany", vec![]));
                    return Ok(0);
                }
                match targets.pop() {
                    Some(target) => send_request(&self.shared, &config, &player, &target).await,
                    None => {
                        sender.send_error(TextComponent::translate(
                            "argument.entity.notfound.player",
                            vec![],
                        ));
                        false
                    }
                }
            }
            Action::Tpa => accept_request(&self.shared, &config, &server, &player),
            Action::TpDeny => deny_request(&self.shared, &server, &player),
            Action::TpCancel => cancel_request(&self.shared, &server, &player),
        };
        Ok(i32::from(result))
    }
}

struct HomeSuggestions(Arc<Shared>);

impl CommandSuggestionHandler for HomeSuggestions {
    async fn suggest(
        &self,
        sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let names: Vec<String> = sender
            .as_player()
            .map(|player| {
                let (_, id) = uuid_key(&player);
                self.0
                    .state()
                    .homes
                    .get(&id)
                    .map(|homes| homes.keys().cloned().collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let prefix = request.remaining.to_lowercase();
        CommandSuggestions {
            start: request.start,
            length: request.remaining.len() as u32,
            values: names
                .into_iter()
                .filter(|value| value.to_lowercase().starts_with(&prefix))
                .map(|value| CommandSuggestion {
                    value,
                    tooltip: None,
                })
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// fiw-warp: homes and random teleport
// ---------------------------------------------------------------------------------------------

/// `TeleportManager.request`: combat, cooldown and pending checks, then the warmup.
fn request_teleport(
    shared: &Shared,
    config: &Config,
    player: &Player,
    label: &'static str,
    kind: Kind,
    target: Target,
) -> bool {
    let (uuid, id) = uuid_key(player);
    let mut state = shared.state();
    let combat = state.combat_seconds(&id);
    if combat > 0 {
        drop(state);
        player.send_system_message(
            TextComponent::text(&format!(
                "You are in combat. You can teleport in {combat}s."
            )),
            false,
        );
        return false;
    }
    let cooldown = state.cooldown_seconds(&id, kind);
    if cooldown > 0 {
        drop(state);
        player.send_system_message(
            legacy(
                &config.messages.cooldown_wait,
                &[("seconds", &cooldown.to_string())],
            ),
            false,
        );
        return false;
    }
    if state.pending.contains_key(&id) {
        drop(state);
        player.send_system_message(legacy(&config.messages.already_pending, &[]), false);
        return false;
    }
    let warmup = match kind {
        Kind::Home => config.home_countdown_seconds,
        Kind::Rtp => config.warmup_seconds,
    };
    let end_tick = state.tick + warmup * TICKS_PER_SECOND;
    state.pending.insert(
        id,
        Pending {
            uuid,
            label,
            kind,
            end_tick,
            last_second: warmup,
            effects_ticks: 0,
            start: player.get_position(),
            start_health: player.get_health(),
            target,
        },
    );
    drop(state);
    if warmup > 0 {
        show_countdown(player, warmup, label);
    }
    true
}

/// `TeleportManager.showCountdown`.
fn show_countdown(player: &Player, seconds: u64, destination: &str) {
    player.play_sound(Sound::UiButtonClick, SoundCategory::Master, 0.7, 1.0);
    player.show_actionbar(countdown_text(destination, seconds));
}

/// `TeleportManager.cancel` and the cancels in its tick.
fn cancel_pending(state: &mut State, player: &Player, id: &str, message: &str) {
    let Some(pending) = state.pending.remove(id) else {
        return;
    };
    release_search(player, &pending.target);
    clear_actionbar(player);
    player.play_sound(Sound::EntityVillagerNo, SoundCategory::Master, 0.8, 1.0);
    player.send_system_message(legacy(message, &[]), false);
}

async fn start_rtp(shared: &Shared, config: &Config, server: &Server, player: &Player) -> bool {
    let own = own_world(server, &player.get_world());
    if !own.is_empty() {
        named_world(server, &own, RTP_DIMENSION).await;
    }
    if rtp_world(server, config, &own).is_none() {
        player.send_system_message(legacy(&config.messages.rtp_no_safe_location, &[]), false);
        return false;
    }
    let search = RtpSearch {
        own_world: own,
        rotation: (player.get_yaw(), player.get_pitch()),
        ..RtpSearch::default()
    };
    request_teleport(
        shared,
        config,
        player,
        "random location",
        Kind::Rtp,
        Target::Rtp(search),
    )
}

fn start_home(
    shared: &Shared,
    config: &Config,
    server: &Server,
    player: &Player,
    name: &str,
) -> bool {
    let (_, id) = uuid_key(player);
    let home = shared
        .state()
        .homes
        .get(&id)
        .and_then(|homes| homes.get(name))
        .cloned();
    let Some(home) = home else {
        player.send_system_message(
            legacy(&config.messages.home_not_found, &[("name", name)]),
            false,
        );
        return false;
    };
    // Homes set before the world was stored are in the main world.
    let home_world = home
        .world_name
        .as_deref()
        .map_or_else(String::new, |name| survival_world_of(server, name));
    if home_world != own_world(server, &player.get_world()) {
        player.send_system_message(legacy(OTHER_WORLD, &[]), false);
        return false;
    }
    request_teleport(
        shared,
        config,
        player,
        "home",
        Kind::Home,
        Target::Home(home),
    )
}

/// `FiwWarpCommands.setHome`.
fn set_home(shared: &Shared, config: &Config, player: &Player, requested: Option<&str>) -> bool {
    let (_, id) = uuid_key(player);
    let mut state = shared.state();
    let homes = state.homes.entry(id).or_default();
    let name = match requested {
        Some(name) => name.trim().to_lowercase(),
        None if homes.is_empty() => "home".to_string(),
        None => (1..)
            .map(|suffix| format!("home_{suffix}"))
            .find(|candidate| !homes.contains_key(candidate))
            .unwrap_or_default(),
    };
    let valid = (1..=HOME_NAME_MAX).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid {
        drop(state);
        player.send_system_message(
            TextComponent::text(
                "Home names may only use letters, numbers, underscores, and hyphens.",
            ),
            false,
        );
        return false;
    }
    if homes.contains_key(&name) {
        drop(state);
        player.send_system_message(
            legacy(&config.messages.home_already_exists, &[("name", &name)]),
            false,
        );
        return false;
    }
    if homes.len() >= config.max_homes {
        drop(state);
        player.send_system_message(
            legacy(
                &config.messages.home_limit_reached,
                &[("max", &config.max_homes.to_string())],
            ),
            false,
        );
        return false;
    }
    let position = player.get_position();
    homes.insert(
        name.clone(),
        Home {
            world: player.get_world().get_dimension(),
            world_name: Some(player.get_world().get_name()),
            x: position.0,
            y: position.1,
            z: position.2,
            yaw: player.get_yaw(),
            pitch: player.get_pitch(),
        },
    );
    shared.save_homes(&state);
    drop(state);
    player.send_system_message(legacy(&config.messages.home_set, &[("name", &name)]), false);
    true
}

/// fiw-warp's `HomeMenu`: a 3-row chest with at most two beds in the middle.
async fn open_home_menu(shared: &Shared, player: &Player, delete: bool) -> bool {
    let (_, id) = uuid_key(player);
    let homes: Vec<(String, Home)> = shared
        .state()
        .homes
        .get(&id)
        .map(|homes| {
            homes
                .iter()
                .take(2)
                .map(|(name, home)| (name.clone(), home.clone()))
                .collect()
        })
        .unwrap_or_default();
    let title = if delete {
        "Delete a Home"
    } else {
        "Your Homes"
    };
    let gui = Gui::new(Screen::Generic9x3, TextComponent::text(title));
    gui.set_allow_grab_items(false).await;
    gui.set_allow_put_items(false).await;
    for slot in 0..MENU_SIZE {
        let pane = ItemStack::new("minecraft:gray_stained_glass_pane", 1);
        pane.set_custom_name(Some(
            TextComponent::text("Gray Stained Glass Pane").italic(false),
        ))
        .await;
        gui.set_item(slot, pane).await;
    }
    if homes.is_empty() {
        let item = ItemStack::new("minecraft:red_bed", 1);
        item.set_custom_name(Some(TextComponent::text("No homes set").italic(false)))
            .await;
        item.set_lore(vec![TextComponent::text("Use /sethome to save a home")])
            .await;
        gui.set_item(13, item).await;
    }
    let slots: &[u32] = if homes.len() == 1 { &[13] } else { &[12, 14] };
    let mut open = Vec::new();
    for ((name, home), &slot) in homes.iter().zip(slots) {
        let bed = if delete {
            "minecraft:red_bed"
        } else {
            "minecraft:purple_bed"
        };
        let item = ItemStack::new(bed, 1);
        item.set_custom_name(Some(TextComponent::text(name).italic(false)))
            .await;
        let mut lore = Vec::new();
        if delete {
            lore.push(colored("Click to delete", NamedColor::Red).italic(false));
        }
        lore.push(colored(&format!("World: {}", home.world), NamedColor::Gray).italic(false));
        lore.push(
            TextComponent::text(&format!(
                "X: {}  Y: {}  Z: {}",
                home.x as i32, home.y as i32, home.z as i32
            ))
            .color_rgb(rgb(ACCENT_COLOR))
            .italic(false),
        );
        item.set_lore(lore).await;
        gui.set_item(slot, item).await;
        open.push((slot, name.clone()));
    }
    player.open_gui(gui).await;
    // Set after opening: opening closes the previous menu, which clears its entry.
    shared.state().open_menus.insert(
        id,
        OpenMenu {
            delete,
            slots: open,
        },
    );
    true
}

struct MenuClickHandler(Arc<Shared>);

impl EventHandler<InventoryClickEvent> for MenuClickHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryClickEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let (uuid, id) = uuid_key(&event.player);
        let clicked = {
            let state = self.0.state();
            let Some(menu) = state.open_menus.get(&id) else {
                return;
            };
            let home = u32::try_from(event.slot).ok().and_then(|slot| {
                menu.slots
                    .iter()
                    .find(|(home_slot, _)| *home_slot == slot)
                    .map(|(_, name)| name.clone())
            });
            home.map(|home| (home, menu.delete))
        };
        // Nothing in the menu can be moved.
        event.cancelled = true;
        let Some((home, delete)) = clicked else {
            {
                let _ = event_ref.set(event);
                return;
            }
        };
        let shared = Arc::clone(&self.0);
        // Act on the next tick, outside the click handling.
        schedule_delayed_task(1, move |server| async move {
            let Some(player) = find_player(&server, uuid) else {
                return;
            };
            player.close_inventory().await;
            let config = shared.config();
            if delete {
                delete_home(&shared, &config, &player, &home);
            } else {
                start_home(&shared, &config, &server, &player, &home);
            }
        });
        let _ = event_ref.set(event);
    }
}

fn delete_home(shared: &Shared, config: &Config, player: &Player, name: &str) {
    let (_, id) = uuid_key(player);
    let mut state = shared.state();
    let removed = state
        .homes
        .get_mut(&id)
        .is_some_and(|homes| homes.remove(name).is_some());
    if removed {
        shared.save_homes(&state);
    }
    drop(state);
    let message = if removed {
        &config.messages.home_deleted
    } else {
        &config.messages.home_not_found
    };
    player.send_system_message(legacy(message, &[("name", name)]), false);
}

struct MenuCloseHandler(Arc<Shared>);

impl EventHandler<InventoryCloseEvent> for MenuCloseHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryCloseEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let (_, id) = uuid_key(&event.player);
        self.0.state().open_menus.remove(&id);
    }
}

/// `Teleporter.portalBurst`.
fn portal_burst(world: &World, position: Position) {
    world.spawn_particle(
        Particle::Portal,
        (position.0, position.1 + 1.0, position.2),
        (0.4, 1.0, 0.4),
        0.2,
        40,
    );
    world.play_sound(
        Sound::EntityEndermanTeleport,
        SoundCategory::Players,
        position,
        0.8,
        1.0,
    );
}

/// `Teleporter.warmupEffect`; flamex-tpa uses the same burst.
fn warmup_effect(player: &Player) {
    teleport_particles(
        &player.get_world(),
        player.get_position(),
        Particle::Portal,
        6,
    );
}

/// flamex-tpa `spawnTeleportParticles`.
fn teleport_particles(world: &World, position: Position, particle: Particle, count: i32) {
    world.spawn_particle(
        particle,
        (position.0, position.1 + 1.0, position.2),
        (0.4, 0.6, 0.4),
        0.02,
        count,
    );
}

// ---------------------------------------------------------------------------------------------
// flamex-tpa: teleport requests
// ---------------------------------------------------------------------------------------------

async fn send_request(shared: &Shared, config: &Config, sender: &Player, target: &Player) -> bool {
    let (sender_uuid, sender_id) = uuid_key(sender);
    let (target_uuid, target_id) = uuid_key(target);
    let target_name = target.get_name();
    if sender_id == target_id {
        tell(
            sender,
            "You cannot send a teleport request to yourself.",
            NamedColor::Red,
        );
        return false;
    }
    let mut state = shared.state();
    if state.teleports.contains_key(&sender_id) {
        drop(state);
        tell(
            sender,
            "You already have a teleport countdown in progress.",
            NamedColor::Red,
        );
        return false;
    }
    let tick = state.tick;
    if let Some(until) = state.tpa_cooldowns.get(&sender_id).copied()
        && until > tick
    {
        drop(state);
        tell(
            sender,
            &format!(
                "You must wait {}s before sending another request.",
                seconds_ceil(until - tick)
            ),
            NamedColor::Red,
        );
        return false;
    }
    if state.outgoing.contains_key(&sender_id) {
        drop(state);
        tell(
            sender,
            "You already have an outgoing teleport request. Use /tpcancel first.",
            NamedColor::Red,
        );
        return false;
    }
    if state.incoming.contains_key(&target_id) {
        drop(state);
        tell(
            sender,
            &format!("{target_name} already has a pending teleport request."),
            NamedColor::Red,
        );
        return false;
    }
    let sender_name = sender.get_name();
    state.outgoing.insert(
        sender_id.clone(),
        TpaRequest {
            requester: sender_uuid,
            target: target_uuid,
            requester_name: sender_name.clone(),
            target_name: target_name.clone(),
            expires: tick + config.tpa.request_expiry_seconds * TICKS_PER_SECOND,
        },
    );
    state.incoming.insert(target_id, sender_id.clone());
    state.tpa_cooldowns.insert(
        sender_id,
        tick + config.tpa.cooldown_seconds * TICKS_PER_SECOND,
    );
    drop(state);
    tell(
        sender,
        &format!(
            "Teleport request sent to {target_name}. It expires in {} seconds.",
            config.tpa.request_expiry_seconds
        ),
        NamedColor::Green,
    );

    // `playerLine`: role glyph, name, separator, message.
    let glyph = if sender.has_permission(OWNER_ROLE.to_string()).await {
        "\u{e004} "
    } else if sender.has_permission(ADMIN_ROLE.to_string()).await {
        "\u{e005} "
    } else {
        ""
    };
    let line = TextComponent::text(glyph)
        .add_child(colored(&sender_name, NamedColor::White))
        .add_child(colored(" » ", NamedColor::DarkGray))
        .add_child(colored("wants to teleport to you.", NamedColor::White));
    target.send_system_message(line, false);

    let accept = colored("[ACCEPT]", NamedColor::Green)
        .click_run_command("/tpa")
        .hover_show_text(TextComponent::text("Accept this request"));
    let deny = colored("[DENY]", NamedColor::Red)
        .click_run_command("/tpdeny")
        .hover_show_text(TextComponent::text("Deny this request"));
    let buttons = TextComponent::text("   ")
        .add_child(accept)
        .add_child(TextComponent::text("   "))
        .add_child(deny);
    target.send_system_message(buttons, false);
    true
}

/// The open request to `target`, or `None` after telling them there isn't one (or it expired).
fn take_incoming(shared: &Shared, server: &Server, target: &Player) -> Option<TpaRequest> {
    let (_, target_id) = uuid_key(target);
    let mut state = shared.state();
    let request = state
        .incoming
        .get(&target_id)
        .cloned()
        .and_then(|requester| state.remove_request(&requester));
    let Some(request) = request else {
        drop(state);
        tell(
            target,
            "You have no pending teleport request.",
            NamedColor::Red,
        );
        return None;
    };
    if request.expires <= state.tick {
        drop(state);
        expire(server, &request);
        tell(
            target,
            "That teleport request has expired.",
            NamedColor::Red,
        );
        return None;
    }
    Some(request)
}

fn accept_request(shared: &Shared, config: &Config, server: &Server, target: &Player) -> bool {
    let Some(request) = take_incoming(shared, server, target) else {
        return false;
    };
    let Some(requester) = find_player(server, request.requester) else {
        tell(
            target,
            &format!("{} is no longer online.", request.requester_name),
            NamedColor::Red,
        );
        return false;
    };
    if own_world(server, &requester.get_world()) != own_world(server, &target.get_world()) {
        for player in [&requester, target] {
            player.send_system_message(legacy(OTHER_WORLD, &[]), false);
        }
        return false;
    }
    let target_name = target.get_name();
    let requester_name = requester.get_name();
    tell(
        target,
        &format!("You accepted {requester_name}'s teleport request."),
        NamedColor::Green,
    );
    tell(
        &requester,
        &format!("{target_name} accepted your teleport request."),
        NamedColor::Green,
    );
    let seconds = config.tpa.countdown_seconds;
    let (requester_uuid, requester_id) = uuid_key(&requester);
    shared.state().teleports.insert(
        requester_id,
        TpaCountdown {
            uuid: requester_uuid,
            target: target.get_id(),
            target_name: target_name.clone(),
            ticks_remaining: seconds * TICKS_PER_SECOND,
            last_shown: seconds,
        },
    );
    tell(
        &requester,
        &format!("Teleporting to {target_name}."),
        NamedColor::White,
    );
    tell(
        target,
        &format!("Teleporting {requester_name} to you."),
        NamedColor::White,
    );
    for player in [&requester, target] {
        player.play_sound(
            Sound::EntityExperienceOrbPickup,
            SoundCategory::Master,
            0.8,
            1.15,
        );
    }
    show_tpa_countdown(&requester, &target_name, seconds);
    true
}

fn deny_request(shared: &Shared, server: &Server, target: &Player) -> bool {
    let Some(request) = take_incoming(shared, server, target) else {
        return false;
    };
    tell(
        target,
        &format!("You denied {}'s teleport request.", request.requester_name),
        NamedColor::Gray,
    );
    if let Some(requester) = find_player(server, request.requester) {
        tell(
            &requester,
            &format!("{} denied your teleport request.", target.get_name()),
            NamedColor::Red,
        );
    }
    true
}

fn cancel_request(shared: &Shared, server: &Server, sender: &Player) -> bool {
    let (_, sender_id) = uuid_key(sender);
    let Some(request) = shared.state().remove_request(&sender_id) else {
        tell(
            sender,
            "You have no outgoing teleport request to cancel.",
            NamedColor::Red,
        );
        return false;
    };
    tell(
        sender,
        &format!(
            "Your teleport request to {} was cancelled.",
            request.target_name
        ),
        NamedColor::Gray,
    );
    if let Some(target) = find_player(server, request.target) {
        tell(
            &target,
            &format!("{} cancelled their teleport request.", sender.get_name()),
            NamedColor::Gray,
        );
    }
    true
}

/// flamex-tpa `expire`; the request is already removed.
fn expire(server: &Server, request: &TpaRequest) {
    if let Some(requester) = find_player(server, request.requester) {
        tell(
            &requester,
            &format!("Your teleport request to {} expired.", request.target_name),
            NamedColor::Gray,
        );
    }
    if let Some(target) = find_player(server, request.target) {
        tell(
            &target,
            &format!("{}'s teleport request expired.", request.requester_name),
            NamedColor::Gray,
        );
    }
}

/// flamex-tpa `showCountdown`.
fn show_tpa_countdown(player: &Player, target_name: &str, seconds: u64) {
    player.show_actionbar(countdown_text(target_name, seconds));
    player.play_sound(Sound::UiButtonClick, SoundCategory::Master, 0.7, 1.0);
}

/// flamex-tpa `completeTeleport`.
async fn complete_tpa(requester: &Player, target: &Player) {
    teleport_particles(
        &requester.get_world(),
        requester.get_position(),
        Particle::Poof,
        18,
    );
    let world = target.get_world();
    requester
        .teleport(
            target.get_position(),
            Some(target.get_yaw()),
            Some(target.get_pitch()),
            world,
        )
        .await;
    clear_actionbar(requester);
    let world = requester.get_world();
    teleport_particles(&world, requester.get_position(), Particle::Portal, 36);
    tell(
        requester,
        &format!("Teleported to {}.", target.get_name()),
        NamedColor::Green,
    );
    tell(
        target,
        &format!("{} teleported to you.", requester.get_name()),
        NamedColor::Green,
    );
    for player in [requester, target] {
        world.play_sound(
            Sound::EntityEndermanTeleport,
            SoundCategory::Players,
            player.get_position(),
            0.8,
            1.0,
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Combat
// ---------------------------------------------------------------------------------------------

struct DamageHandler(Arc<Shared>);

impl EventHandler<EntityDamageByEntityEvent> for DamageHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, EntityDamageByEntityEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        if event.cancelled || event.entity_id == event.damager_id {
            return;
        }
        let mut victim = None;
        let mut attacker = None;
        for player in server.get_all_players() {
            let entity_id = player.as_entity().get_id() as i32;
            if entity_id == event.entity_id {
                victim = Some(player);
            } else if entity_id == event.damager_id {
                attacker = Some(player);
            }
        }
        let config = self.0.config();
        let mut state = self.0.state();
        // `AttackEntityCallback` -> `TeleportManager.onAttack`.
        if let Some(attacker) = &attacker {
            let (_, id) = uuid_key(attacker);
            cancel_pending(&mut state, attacker, &id, &config.messages.cancelled_attack);
        }
        if event.damage > 0.0 {
            if let Some(victim) = &victim {
                // `TeleportManager.onDamage`, then the victim is in combat.
                let (_, id) = uuid_key(victim);
                cancel_pending(&mut state, victim, &id, &config.messages.cancelled_damage);
                mark_combat(&mut state, &config, victim);
            }
            if let Some(attacker) = &attacker {
                mark_combat(&mut state, &config, attacker);
            }
        }
    }
}

/// `CombatManager.mark`.
fn mark_combat(state: &mut State, config: &Config, player: &Player) {
    let (uuid, id) = uuid_key(player);
    let seconds = config.combat_seconds;
    state.combat.insert(
        id,
        Combat {
            uuid,
            until: state.tick + seconds * TICKS_PER_SECOND,
            last_shown: seconds,
        },
    );
    show_combat(player, seconds);
}

/// `CombatManager.showTimer`.
fn show_combat(player: &Player, seconds: u64) {
    player.show_actionbar(
        colored("Combat: ", NamedColor::White)
            .add_child(TextComponent::text(&format!("{seconds}s")).color_rgb(rgb(ACCENT_COLOR))),
    );
}

struct RespawnHandler(Arc<Shared>);

impl EventHandler<PlayerRespawnEvent> for RespawnHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerRespawnEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        // flamex-tpa `resetCombatTimer`.
        clear_actionbar(&event.player);
        let (_, id) = uuid_key(&event.player);
        self.0.state().combat.remove(&id);
    }
}

struct LeaveHandler(Arc<Shared>);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let player = &event.player;
        let (_, id) = uuid_key(player);
        let name = player.get_name();
        let mut state = self.0.state();
        if let Some(pending) = state.pending.remove(&id) {
            release_search(player, &pending.target);
        }
        state.combat.remove(&id);
        state.open_menus.remove(&id);

        // flamex-tpa `onDisconnect`.
        let mut messages = Vec::new();
        if let Some(sent) = state.remove_request(&id) {
            messages.push((
                sent.target,
                format!("{name} left; their teleport request was cancelled."),
                NamedColor::Gray,
            ));
        }
        if let Some(requester) = state.incoming.get(&id).cloned()
            && let Some(received) = state.remove_request(&requester)
        {
            messages.push((
                received.requester,
                format!("{name} left; your teleport request was cancelled."),
                NamedColor::Gray,
            ));
        }
        if let Some(own) = state.teleports.remove(&id) {
            messages.push((
                own.target,
                format!("{name} disconnected; the teleport was cancelled."),
                NamedColor::Gray,
            ));
        }
        let own_uuid = player.get_id().to_string();
        let waiting: Vec<String> = state
            .teleports
            .iter()
            .filter(|(_, countdown)| countdown.target.to_string() == own_uuid)
            .map(|(requester, _)| requester.clone())
            .collect();
        for requester in waiting {
            if let Some(countdown) = state.teleports.remove(&requester) {
                messages.push((
                    countdown.uuid,
                    format!("{name} disconnected; the teleport was cancelled."),
                    NamedColor::Red,
                ));
            }
        }
        drop(state);
        for (uuid, message, color) in messages {
            if let Some(other) = find_player(&server, uuid) {
                tell(&other, &message, color);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Tick
// ---------------------------------------------------------------------------------------------

struct TickHandler(Arc<Shared>);

/// Work the tick does after releasing the state lock, because it fires events.
enum Deferred {
    Teleport(Player, Pending, Position, Option<(f32, f32)>, World),
    Expire(TpaRequest),
    Tpa(Player, Player),
}

impl EventHandler<ServerTickEndEvent> for TickHandler {
    async fn handle(&self, server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        let config = self.0.config();
        load_target_worlds(&self.0, &server).await;
        let mut deferred = Vec::new();
        {
            let mut state = self.0.state();
            state.tick += 1;
            tick_pending(&mut state, &config, &server, &mut deferred);
            tick_tpa(&mut state, &server, &mut deferred);
            tick_combat(&mut state, &server);
        }
        for action in deferred {
            match action {
                Deferred::Teleport(player, pending, position, rotation, world) => {
                    complete_teleport(&player, &pending, position, rotation, world, &config).await;
                }
                Deferred::Expire(request) => expire(&server, &request),
                // Either of them may have changed worlds during the countdown.
                Deferred::Tpa(requester, target) => {
                    if own_world(&server, &requester.get_world())
                        == own_world(&server, &target.get_world())
                    {
                        complete_tpa(&requester, &target).await;
                    } else {
                        requester.send_system_message(legacy(OTHER_WORLD, &[]), false);
                    }
                }
            }
        }
    }
}

/// Loads the worlds pending teleports go to, before the tick takes the state lock.
async fn load_target_worlds(shared: &Shared, server: &Server) {
    let targets: Vec<(String, String)> = shared
        .state()
        .pending
        .values()
        .filter_map(|pending| match &pending.target {
            Target::Rtp(search) if !search.own_world.is_empty() => {
                Some((search.own_world.clone(), RTP_DIMENSION.to_string()))
            }
            Target::Home(home) => Some((home.world_name.clone()?, home.world.clone())),
            Target::Rtp(_) => None,
        })
        .collect();
    for (name, dimension) in targets {
        named_world(server, &name, &dimension).await;
    }
}

/// `TeleportManager.tick`.
fn tick_pending(state: &mut State, config: &Config, server: &Server, deferred: &mut Vec<Deferred>) {
    let ids: Vec<String> = state.pending.keys().cloned().collect();
    for id in ids {
        let Some(pending) = state.pending.get(&id) else {
            continue;
        };
        let Some(player) = find_player(server, pending.uuid) else {
            if let Some(pending) = state.pending.remove(&id) {
                release_targets(server, &pending.target);
            }
            continue;
        };
        let position = player.get_position();
        let (dx, dy, dz) = (
            position.0 - pending.start.0,
            position.1 - pending.start.1,
            position.2 - pending.start.2,
        );
        if dx * dx + dy * dy + dz * dz > MOVE_THRESHOLD_SQ {
            cancel_pending(state, &player, &id, &config.messages.cancelled_moved);
            continue;
        }
        if player.get_health() < pending.start_health {
            cancel_pending(state, &player, &id, &config.messages.cancelled_damage);
            continue;
        }

        if matches!(pending.target, Target::Rtp(_)) && advance_search(state, config, server, &id) {
            if let Some(pending) = state.pending.remove(&id) {
                release_search(&player, &pending.target);
            }
            clear_actionbar(&player);
            player.send_system_message(legacy(&config.messages.rtp_no_safe_location, &[]), false);
            continue;
        }

        let tick = state.tick;
        let Some(pending) = state.pending.get_mut(&id) else {
            continue;
        };
        if tick < pending.end_tick {
            let seconds = seconds_ceil(pending.end_tick - tick);
            if seconds != pending.last_second {
                pending.last_second = seconds;
                show_countdown(&player, seconds, pending.label);
            }
            pending.effects_ticks += 1;
            if pending.effects_ticks.is_multiple_of(10) {
                warmup_effect(&player);
            }
            continue;
        }
        let destination = match &pending.target {
            Target::Rtp(search) => match search.found {
                Some((position, _, _)) => rtp_world(server, config, &search.own_world)
                    .map(|world| (position, Some(search.rotation), world)),
                // Still searching: teleport as soon as a spot turns up.
                None => continue,
            },
            Target::Home(home) => home
                .world_name
                .as_deref()
                .and_then(|name| loaded_world(server, name, &home.world))
                .or_else(|| find_world(server, &home.world))
                .map(|world| {
                    (
                        (home.x, home.y, home.z),
                        Some((home.yaw, home.pitch)),
                        world,
                    )
                }),
        };
        let Some(pending) = state.pending.remove(&id) else {
            continue;
        };
        clear_actionbar(&player);
        let Some((position, rotation, world)) = destination else {
            release_search(&player, &pending.target);
            player.send_system_message(legacy(&config.messages.dimension_unavailable, &[]), false);
            continue;
        };
        let cooldown = match pending.kind {
            Kind::Home => config.home_cooldown_seconds,
            Kind::Rtp => config.rtp_cooldown_seconds,
        };
        if cooldown == 0 {
            state.cooldowns.remove(&(id.clone(), pending.kind));
        } else {
            state.cooldowns.insert(
                (id.clone(), pending.kind),
                tick + cooldown * TICKS_PER_SECOND,
            );
        }
        deferred.push(Deferred::Teleport(
            player, pending, position, rotation, world,
        ));
    }
}

/// `TeleportManager.complete` and `Teleporter.teleport`.
async fn complete_teleport(
    player: &Player,
    pending: &Pending,
    position: Position,
    rotation: Option<(f32, f32)>,
    world: World,
    config: &Config,
) {
    portal_burst(&player.get_world(), player.get_position());
    if let Target::Rtp(search) = &pending.target
        && let Some((_, (cx, cz), true)) = search.found
    {
        // Kept loaded for the countdown; unforce after the player is there.
        let dimension = world.get_dimension();
        schedule_delayed_task(40, move |server| async move {
            if let Some(world) = find_world(&server, &dimension) {
                world.set_chunk_force_loaded(cx, cz, false);
            }
        });
    }
    let (yaw, pitch) = rotation.unzip();
    player.teleport(position, yaw, pitch, world).await;
    portal_burst(&player.get_world(), player.get_position());
    player.send_system_message(
        legacy(&config.messages.teleported, &[("label", pending.label)]),
        false,
    );
}

/// flamex-tpa's tick: request expiry, cooldowns and countdowns.
fn tick_tpa(state: &mut State, server: &Server, deferred: &mut Vec<Deferred>) {
    let tick = state.tick;
    let expired: Vec<String> = state
        .outgoing
        .iter()
        .filter(|(_, request)| request.expires <= tick)
        .map(|(id, _)| id.clone())
        .collect();
    for id in expired {
        if let Some(request) = state.remove_request(&id) {
            deferred.push(Deferred::Expire(request));
        }
    }
    state.tpa_cooldowns.retain(|_, until| *until > tick);

    let ids: Vec<String> = state.teleports.keys().cloned().collect();
    for id in ids {
        let Some(countdown) = state.teleports.get_mut(&id) else {
            continue;
        };
        let Some(requester) = find_player(server, countdown.uuid) else {
            state.teleports.remove(&id);
            continue;
        };
        let Some(target) = find_player(server, countdown.target) else {
            // flamex-tpa `cancelTeleport`.
            if let Some(removed) = state.teleports.remove(&id) {
                tell(
                    &requester,
                    &format!(
                        "{} left the server; teleport cancelled.",
                        removed.target_name
                    ),
                    NamedColor::Red,
                );
            }
            continue;
        };
        countdown.ticks_remaining = countdown.ticks_remaining.saturating_sub(1);
        let seconds = seconds_ceil(countdown.ticks_remaining);
        if seconds > 0 && seconds != countdown.last_shown {
            countdown.last_shown = seconds;
            show_tpa_countdown(&requester, &countdown.target_name, seconds);
        }
        let remaining = countdown.ticks_remaining;
        if remaining > 0 && remaining.is_multiple_of(10) {
            warmup_effect(&requester);
        }
        if remaining == 0 {
            state.teleports.remove(&id);
            deferred.push(Deferred::Tpa(requester, target));
        }
    }
}

/// `CombatManager.tick`.
fn tick_combat(state: &mut State, server: &Server) {
    let ids: Vec<String> = state.combat.keys().cloned().collect();
    for id in ids {
        let Some(uuid) = state.combat.get(&id).map(|combat| combat.uuid) else {
            continue;
        };
        let Some(player) = find_player(server, uuid) else {
            state.combat.remove(&id);
            continue;
        };
        let seconds = state.combat_seconds(&id);
        if seconds == 0 {
            clear_actionbar(&player);
            continue;
        }
        if let Some(combat) = state.combat.get_mut(&id)
            && combat.last_shown != seconds
        {
            combat.last_shown = seconds;
            show_combat(&player, seconds);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Random teleport search
// ---------------------------------------------------------------------------------------------

/// Releases chunks a search force-loaded.
fn release_search(player: &Player, target: &Target) {
    release_in(&player.get_world(), target);
}

fn release_targets(server: &Server, target: &Target) {
    if let Some(world) = server.get_all_worlds().into_iter().next() {
        release_in(&world, target);
    }
}

fn release_in(world: &World, target: &Target) {
    let Target::Rtp(search) = target else {
        return;
    };
    let world = search.world.as_ref().unwrap_or(world);
    for probe in &search.probes {
        if probe.forced {
            world.set_chunk_force_loaded(probe.chunk.0, probe.chunk.1, false);
        }
    }
    if let Some((_, (cx, cz), true)) = search.found {
        world.set_chunk_force_loaded(cx, cz, false);
    }
}

/// One step of the search. Returns true once every attempt is used up without a spot.
fn advance_search(state: &mut State, config: &Config, server: &Server, id: &str) -> bool {
    let own = match state.pending.get(id) {
        Some(Pending {
            target: Target::Rtp(search),
            ..
        }) => search.own_world.clone(),
        _ => String::new(),
    };
    let Some(world) = rtp_world(server, config, &own) else {
        return true;
    };
    let tick = state.tick;
    let Some(Pending {
        target: Target::Rtp(search),
        ..
    }) = state.pending.get_mut(id)
    else {
        return false;
    };
    if search.world.is_none() {
        search.world = rtp_world(server, config, &own);
    }
    if search.found.is_some() {
        return false;
    }
    let mut probes = std::mem::take(&mut search.probes);
    let attempts = search.attempts;

    // Check the chunks in the order they were picked, so a chunk that loads quickly because it
    // already exists can't win over a fresh one picked before it: every spot is equally likely.
    let mut found = None;
    while let Some(probe) = probes.first() {
        let (cx, cz) = probe.chunk;
        if let Some(chunk) = world.get_chunk(cx, cz) {
            let spot = find_safe_spot(state, config, &world, &chunk, cx, cz);
            let probe = probes.remove(0);
            if let Some(position) = spot {
                // Keep the chunk until the teleport so it can't unload in between.
                found = Some((position, probe.chunk, probe.forced));
                break;
            }
            if probe.forced {
                world.set_chunk_force_loaded(cx, cz, false);
            }
            continue;
        }
        if tick.saturating_sub(probe.started) > config.rtp.chunk_timeout_ticks {
            let probe = probes.remove(0);
            if probe.forced {
                world.set_chunk_force_loaded(cx, cz, false);
            }
            continue;
        }
        break;
    }

    if let Some(found) = found {
        for probe in probes {
            if probe.forced {
                world.set_chunk_force_loaded(probe.chunk.0, probe.chunk.1, false);
            }
        }
        if let Some(Pending {
            target: Target::Rtp(search),
            ..
        }) = state.pending.get_mut(id)
        {
            search.found = Some(found);
        }
        return false;
    }

    // Request new chunks.
    let (center_x, center_z) = match (config.rtp.center_x, config.rtp.center_z) {
        (Some(x), Some(z)) => (x, z),
        _ => {
            let spawn = world.get_spawn_location().pos;
            (spawn.x, spawn.z)
        }
    };
    let border = world.get_border();
    let mut attempts = attempts;
    while probes.len() < config.rtp.parallel_chunks && attempts < config.rtp.max_attempts {
        attempts += 1;
        let radius = config.rtp.radius;
        let x = center_x + state.random_range(-radius, radius);
        let z = center_z + state.random_range(-radius, radius);
        if (x - center_x).abs().max((z - center_z).abs()) < config.rtp.min_radius
            || !border.contains(f64::from(x), f64::from(z))
        {
            continue;
        }
        let chunk = (x >> 4, z >> 4);
        if probes.iter().any(|probe| probe.chunk == chunk) {
            continue;
        }
        let forced = world.get_chunk(chunk.0, chunk.1).is_none();
        if forced {
            // Loads (and generates) the chunk on the chunk system, off the tick.
            world.set_chunk_force_loaded(chunk.0, chunk.1, true);
        }
        probes.push(Probe {
            chunk,
            started: tick,
            forced,
        });
    }

    let exhausted = probes.is_empty() && attempts >= config.rtp.max_attempts;
    if let Some(Pending {
        target: Target::Rtp(search),
        ..
    }) = state.pending.get_mut(id)
    {
        search.probes = probes;
        search.attempts = attempts;
    }
    exhausted
}

/// Tries a few columns of a loaded chunk; returns the feet position of a safe spot.
fn find_safe_spot(
    state: &mut State,
    config: &Config,
    world: &World,
    chunk: &pumpkin_plugin_api::world::Chunk,
    cx: i32,
    cz: i32,
) -> Option<Position> {
    let min_y = world.get_min_y();
    for _ in 0..COLUMNS_PER_CHUNK {
        let local_x = state.random_range(1, 14);
        let local_z = state.random_range(1, 14);
        let x = (cx << 4) + local_x;
        let z = (cz << 4) + local_z;
        let top = chunk.get_top_block_y(local_x, local_z);
        // The top can mean the block or the air above it; scan a little to be sure.
        for y in ((top - 3).max(min_y)..=top + 1).rev() {
            let ground = safety(
                state,
                config,
                world.get_block_state_id(BlockPos { x, y, z }),
            );
            if ground.0 {
                continue;
            }
            if !ground.1 {
                break;
            }
            let feet = safety(
                state,
                config,
                world.get_block_state_id(BlockPos { x, y: y + 1, z }),
            );
            let head = safety(
                state,
                config,
                world.get_block_state_id(BlockPos { x, y: y + 2, z }),
            );
            // Players land one block above the ground and drop onto it, so that block is free too.
            let above = safety(
                state,
                config,
                world.get_block_state_id(BlockPos { x, y: y + 3, z }),
            );
            if feet.0 && head.0 && above.0 {
                return Some((f64::from(x) + 0.5, f64::from(y + 2), f64::from(z) + 0.5));
            }
            break;
        }
    }
    None
}

/// (a player can stand in it, a player can stand on it) for a block state.
fn safety(state: &mut State, config: &Config, id: u16) -> (bool, bool) {
    if let Some(&safety) = state.block_safety.get(&id) {
        return safety;
    }
    let safety =
        pumpkin_plugin_api::world::get_block_state_by_id(id).map_or((false, false), |block| {
            let unsafe_block = config.rtp.unsafe_blocks.contains(&block.block_name)
                || (config.rtp.avoid_leaves && block.block_name.ends_with("_leaves"));
            let passable = block.collision_shapes.is_empty() && !block.is_liquid && !unsafe_block;
            let ground = !block.collision_shapes.is_empty()
                && !block.is_liquid
                && !unsafe_block
                && (block.up_side_solid || block.up_center_solid);
            (passable, ground)
        });
    state.block_safety.insert(id, safety);
    safety
}

pumpkin_plugin_api::register_plugin!(RtpHomesPlugin);
