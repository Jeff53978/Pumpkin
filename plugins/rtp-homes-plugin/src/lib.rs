//! Random teleport, homes, teleport requests and combat tagging.
//!
//! Every teleport (`/rtp`, `/home`, `/tpa`) waits for a countdown during which the player must
//! stand still and stay out of combat. The countdown and the combat timer show above the
//! hotbar. The random teleport searches for a safe spot over several ticks: it asks the server
//! to load candidate chunks and only reads blocks once a chunk is loaded, so the tick never
//! waits on chunk generation.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Screen, Server,
    command::{
        Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, CommandSuggestion,
        CommandSuggestions, ConsumedArgs, StringType, SuggestionRequest,
    },
    commands::{CommandHandler, CommandSuggestionHandler},
    common::{BlockPos, ClickType, Position},
    events::{
        EntityDamageByEntityEvent, EventData, EventHandler, EventPriority, InventoryClickEvent,
        InventoryCloseEvent, PlayerDeathEvent, PlayerLeaveEvent, ServerTickEndEvent,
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
const TICKS_PER_SECOND: f64 = 20.0;
const MAX_HOME_NAME_LENGTH: usize = 16;
const COLUMNS_PER_CHUNK: u32 = 12;
const BAR_LENGTH: usize = 20;
const BEDS: [&str; 16] = [
    "purple",
    "magenta",
    "pink",
    "blue",
    "light_blue",
    "cyan",
    "lime",
    "green",
    "yellow",
    "orange",
    "red",
    "brown",
    "white",
    "light_gray",
    "gray",
    "black",
];

// ---------------------------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    /// Chat prefix in front of every message. Uses `&` or `§` colour codes.
    prefix: String,
    /// Main colour of the theme.
    color_primary: String,
    /// Accent colour of the theme.
    color_accent: String,
    /// How often the bars above the hotbar refresh, in ticks.
    actionbar_interval_ticks: u64,
    /// How far a player may move during a countdown before it is cancelled, in blocks.
    cancel_move_distance: f64,
    /// Show portal (enderman) particles around a player during a countdown.
    countdown_particles: bool,
    rtp: RtpConfig,
    homes: HomesConfig,
    tpa: TpaConfig,
    combat: CombatConfig,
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
    /// Countdown before the teleport.
    warmup_seconds: f64,
    /// Wait between two random teleports of the same player. 0 turns it off.
    cooldown_seconds: f64,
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct HomesConfig {
    /// Homes per player (at most 54, the size of the largest menu).
    max_homes: usize,
    warmup_seconds: f64,
    cooldown_seconds: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct TpaConfig {
    warmup_seconds: f64,
    cooldown_seconds: f64,
    /// How long a request stays open.
    expire_seconds: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct CombatConfig {
    /// How long a player stays in combat after the last hit.
    seconds: f64,
    /// Also put a player in combat when a mob hits them.
    tag_on_mob_damage: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            prefix: "&5&l✦ &dServer &8» &7".into(),
            color_primary: "&5".into(),
            color_accent: "&d".into(),
            actionbar_interval_ticks: 2,
            cancel_move_distance: 0.4,
            countdown_particles: true,
            rtp: RtpConfig::default(),
            homes: HomesConfig::default(),
            tpa: TpaConfig::default(),
            combat: CombatConfig::default(),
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
            warmup_seconds: 5.0,
            cooldown_seconds: 0.0,
            max_attempts: 48,
            parallel_chunks: 4,
            chunk_timeout_ticks: 200,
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

impl Default for HomesConfig {
    fn default() -> Self {
        Self {
            max_homes: 9,
            warmup_seconds: 5.0,
            cooldown_seconds: 0.0,
        }
    }
}

impl Default for TpaConfig {
    fn default() -> Self {
        Self {
            warmup_seconds: 5.0,
            cooldown_seconds: 0.0,
            expire_seconds: 60.0,
        }
    }
}

impl Default for CombatConfig {
    fn default() -> Self {
        Self {
            seconds: 8.0,
            tag_on_mob_damage: true,
        }
    }
}

impl Config {
    fn sanitized(mut self) -> Self {
        self.actionbar_interval_ticks = self.actionbar_interval_ticks.clamp(1, 20);
        self.cancel_move_distance = self.cancel_move_distance.max(0.05);
        self.rtp.radius = self.rtp.radius.clamp(16, 29_000_000);
        self.rtp.min_radius = self.rtp.min_radius.clamp(0, self.rtp.radius - 16);
        self.rtp.max_attempts = self.rtp.max_attempts.clamp(1, 1000);
        self.rtp.parallel_chunks = self.rtp.parallel_chunks.clamp(1, 16);
        self.rtp.chunk_timeout_ticks = self.rtp.chunk_timeout_ticks.clamp(20, 2400);
        self.homes.max_homes = self.homes.max_homes.clamp(1, 54);
        for seconds in [
            &mut self.rtp.warmup_seconds,
            &mut self.rtp.cooldown_seconds,
            &mut self.homes.warmup_seconds,
            &mut self.homes.cooldown_seconds,
            &mut self.tpa.warmup_seconds,
            &mut self.tpa.cooldown_seconds,
            &mut self.tpa.expire_seconds,
            &mut self.combat.seconds,
        ] {
            *seconds = seconds.clamp(0.0, 3600.0);
        }
        self
    }

    /// Replaces `&` colour codes and the `{p}` / `{a}` theme placeholders.
    fn color(&self, text: &str) -> String {
        text.replace("{p}", &self.color_primary)
            .replace("{a}", &self.color_accent)
            .replace('&', "§")
    }

    fn message(&self, text: &str) -> TextComponent {
        TextComponent::from_legacy_string(&self.color(&format!("{}{text}", self.prefix)))
    }

    fn plain(&self, text: &str) -> TextComponent {
        TextComponent::from_legacy_string(&self.color(text))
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
// State
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
struct Home {
    world: String,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
}

/// Where a countdown ends.
enum Destination {
    Rtp(RtpSearch),
    Home(String, Home),
    /// To another player, by uuid and name.
    Player(String, String),
}

#[derive(Default)]
struct RtpSearch {
    attempts: u32,
    probes: Vec<Probe>,
    /// The safe spot once found, and whether this plugin force-loaded its chunk.
    found: Option<(Position, (i32, i32), bool)>,
}

struct Probe {
    chunk: (i32, i32),
    started: u64,
    forced: bool,
}

struct Countdown {
    uuid: Uuid,
    start: Position,
    end_tick: u64,
    total_ticks: u64,
    destination: Destination,
}

struct TpaRequest {
    from: Uuid,
    from_name: String,
    /// `/tpahere`: the receiver goes to the sender.
    here: bool,
    expires: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CooldownKind {
    Rtp,
    Home,
    Tpa,
}

#[derive(Default)]
struct State {
    tick: u64,
    rng: u64,
    /// Combat end tick per player uuid.
    combat: HashMap<String, (Uuid, u64)>,
    countdowns: HashMap<String, Countdown>,
    cooldowns: HashMap<(String, CooldownKind), u64>,
    /// Open requests per receiver uuid.
    requests: HashMap<String, Vec<TpaRequest>>,
    /// Home names per slot of the menu a player has open.
    open_menus: HashMap<String, Vec<String>>,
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

    fn combat_left(&self, id: &str) -> Option<u64> {
        self.combat
            .get(id)
            .and_then(|&(_, end)| end.checked_sub(self.tick))
            .filter(|&left| left > 0)
    }

    fn cooldown_left(&self, id: &str, kind: CooldownKind) -> Option<u64> {
        self.cooldowns
            .get(&(id.to_string(), kind))
            .and_then(|end| end.checked_sub(self.tick))
            .filter(|&left| left > 0)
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

fn seconds_to_ticks(seconds: f64) -> u64 {
    (seconds * TICKS_PER_SECOND).round() as u64
}

fn ticks_to_seconds(ticks: u64) -> f64 {
    ticks as f64 / TICKS_PER_SECOND
}

fn uuid_key(player: &Player) -> (Uuid, String) {
    let id = player.get_id();
    (id, id.to_string())
}

/// A bar of `BAR_LENGTH` cells, `fraction` of them in the accent colour.
fn bar(config: &Config, fraction: f64) -> String {
    let filled = ((fraction.clamp(0.0, 1.0)) * BAR_LENGTH as f64).round() as usize;
    format!(
        "{a}{}§8{}",
        "|".repeat(filled),
        "|".repeat(BAR_LENGTH - filled),
        a = config.color(&config.color_accent)
    )
}

fn find_world(server: &Server, dimension: &str) -> Option<World> {
    let worlds = server.get_all_worlds();
    let index = worlds
        .iter()
        .position(|world| world.get_dimension() == dimension)?;
    worlds.into_iter().nth(index)
}

fn rtp_world(server: &Server, config: &Config) -> Option<World> {
    find_world(server, &config.rtp.world).or_else(|| server.get_all_worlds().into_iter().next())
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

    fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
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
        )?;
        context.register_event_handler(
            DamageHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler(
            MenuClickHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true,
        )?;
        context.register_event_handler(
            MenuCloseHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler(
            LeaveHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler(
            DeathHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        )?;
        register_commands(&context, &shared);

        *self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(shared);
        info!("RTP, homes, TPA and combat loaded");
        Ok(())
    }

    fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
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
    Homes,
    SetHome,
    DelHome,
    Tpa,
    TpaHere,
    TpAccept,
    TpDeny,
    Reload,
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

fn register_permission(context: &Context, node: &str, description: &str, op_only: bool) {
    let permission = permission::Permission {
        node: format!("{PLUGIN_NAME}:{node}"),
        description: description.into(),
        default: if op_only {
            permission::PermissionDefault::Op(permission::PermissionLevel::Two)
        } else {
            permission::PermissionDefault::Allow
        },
        children: vec![],
    };
    if let Err(error) = context.register_permission(&permission) {
        warn!(%error, node, "Could not register a permission");
    }
}

fn word(name: &str) -> CommandNode {
    CommandNode::argument(name, &ArgumentType::String(StringType::SingleWord))
}

fn register_commands(context: &Context, shared: &Arc<Shared>) {
    let simple = |names: &[&str], description: &str, node: &str, action: Action| {
        register_permission(context, node, description, matches!(action, Action::Reload));
        let names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        let command = Command::new(&names, description).execute(Handler::new(shared, action));
        (command, node.to_string())
    };

    let (rtp, node) = simple(
        &["rtp", "tpr", "wild"],
        "Teleport to a random safe spot",
        "command.rtp",
        Action::Rtp,
    );
    context.register_command(rtp, &node);

    let (home, node) = simple(&["home"], "Teleport home", "command.home", Action::Home);
    let home = home.then(
        word("name")
            .suggest(HomeSuggestions(Arc::clone(shared)))
            .execute(Handler::new(shared, Action::Home)),
    );
    context.register_command(home, &node);

    let (homes, node) = simple(
        &["homes"],
        "Open your homes",
        "command.homes",
        Action::Homes,
    );
    context.register_command(homes, &node);

    let (sethome, node) = simple(
        &["sethome"],
        "Set a home here",
        "command.sethome",
        Action::SetHome,
    );
    let sethome = sethome.then(word("name").execute(Handler::new(shared, Action::SetHome)));
    context.register_command(sethome, &node);

    let (delhome, node) = simple(
        &["delhome"],
        "Delete a home",
        "command.delhome",
        Action::DelHome,
    );
    let delhome = delhome.then(
        word("name")
            .suggest(HomeSuggestions(Arc::clone(shared)))
            .execute(Handler::new(shared, Action::DelHome)),
    );
    context.register_command(delhome, &node);

    for (names, description, node, action) in [
        (
            &["tpa"][..],
            "Ask to teleport to a player",
            "command.tpa",
            Action::Tpa,
        ),
        (
            &["tpahere"][..],
            "Ask a player to teleport to you",
            "command.tpahere",
            Action::TpaHere,
        ),
    ] {
        register_permission(context, node, description, false);
        let names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        let command = Command::new(&names, description).then(
            word("player")
                .suggest(PlayerSuggestions)
                .execute(Handler::new(shared, action)),
        );
        context.register_command(command, node);
    }

    for (names, description, node, action) in [
        (
            &["tpaccept", "tpyes"][..],
            "Accept a teleport request",
            "command.tpaccept",
            Action::TpAccept,
        ),
        (
            &["tpdeny", "tpno"][..],
            "Deny a teleport request",
            "command.tpdeny",
            Action::TpDeny,
        ),
    ] {
        let (command, node) = simple(names, description, node, action);
        let command = command.then(
            word("player")
                .suggest(RequestSuggestions(Arc::clone(shared)))
                .execute(Handler::new(shared, action)),
        );
        context.register_command(command, &node);
    }

    let reload = CommandNode::literal("reload").execute(Handler::new(shared, Action::Reload));
    register_permission(
        context,
        "command.admin",
        "Reload the RTP/homes config",
        true,
    );
    let admin = Command::new(&["rtphomes".to_string()], "RTP/homes admin").then(reload);
    context.register_command(admin, "command.admin");
}

fn string_arg(args: &ConsumedArgs, name: &str) -> Option<String> {
    match args.get_value(name) {
        Arg::Simple(value) => Some(value),
        _ => None,
    }
}

impl CommandHandler for Handler {
    fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        let config = self.shared.config();
        if let Action::Reload = self.action {
            let new_config = load_config(&self.shared.data_dir);
            *self
                .shared
                .config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = new_config.clone();
            sender.send_message(new_config.message("Config herladen."));
            return Ok(1);
        }
        let Some(player) = sender.as_player() else {
            sender.send_error(config.plain("&cAlleen spelers kunnen dit gebruiken."));
            return Ok(0);
        };
        let name = string_arg(&args, "name");
        match self.action {
            Action::Rtp => start_rtp(&self.shared, &config, &player),
            Action::Home => match name {
                Some(name) => start_home(&self.shared, &config, &player, &name),
                None => open_homes_menu(&self.shared, &config, &player),
            },
            Action::Homes => open_homes_menu(&self.shared, &config, &player),
            Action::SetHome => set_home(
                &self.shared,
                &config,
                &player,
                name.as_deref().unwrap_or("home"),
            ),
            Action::DelHome => {
                if let Some(name) = name {
                    delete_home(&self.shared, &config, &player, &name);
                }
            }
            Action::Tpa | Action::TpaHere => {
                if let Some(target) = string_arg(&args, "player") {
                    send_request(
                        &self.shared,
                        &config,
                        &server,
                        &player,
                        &target,
                        matches!(self.action, Action::TpaHere),
                    );
                }
            }
            Action::TpAccept | Action::TpDeny => answer_request(
                &self.shared,
                &config,
                &server,
                &player,
                string_arg(&args, "player"),
                matches!(self.action, Action::TpAccept),
            ),
            Action::Reload => {}
        }
        Ok(1)
    }
}

struct HomeSuggestions(Arc<Shared>);

impl CommandSuggestionHandler for HomeSuggestions {
    fn suggest(
        &self,
        sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let names = sender
            .as_player()
            .map(|player| {
                let (_, id) = uuid_key(&player);
                self.0
                    .state()
                    .homes
                    .get(&id)
                    .map(|homes| homes.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        suggestions(&request, names)
    }
}

struct PlayerSuggestions;

impl CommandSuggestionHandler for PlayerSuggestions {
    fn suggest(
        &self,
        sender: CommandSender,
        server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let own = sender.get_name();
        let names = server
            .get_all_players()
            .iter()
            .map(Player::get_name)
            .filter(|name| *name != own)
            .collect();
        suggestions(&request, names)
    }
}

struct RequestSuggestions(Arc<Shared>);

impl CommandSuggestionHandler for RequestSuggestions {
    fn suggest(
        &self,
        sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let names = sender
            .as_player()
            .map(|player| {
                let (_, id) = uuid_key(&player);
                self.0
                    .state()
                    .requests
                    .get(&id)
                    .map(|requests| requests.iter().map(|r| r.from_name.clone()).collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        suggestions(&request, names)
    }
}

fn suggestions(request: &SuggestionRequest, values: Vec<String>) -> CommandSuggestions {
    let prefix = request.remaining.to_lowercase();
    CommandSuggestions {
        start: request.start,
        length: request.remaining.len() as u32,
        values: values
            .into_iter()
            .filter(|value| value.to_lowercase().starts_with(&prefix))
            .map(|value| CommandSuggestion {
                value,
                tooltip: None,
            })
            .collect(),
    }
}

// ---------------------------------------------------------------------------------------------
// Starting countdowns
// ---------------------------------------------------------------------------------------------

/// Checks combat and cooldown. Sends the reason and returns false when the player can't go.
fn may_teleport(
    state: &State,
    config: &Config,
    player: &Player,
    id: &str,
    kind: CooldownKind,
) -> bool {
    if let Some(left) = state.combat_left(id) {
        player.send_system_message(
            config.message(&format!(
                "&cJe bent in combat! &7Wacht nog {{a}}{:.1}s&7.",
                ticks_to_seconds(left)
            )),
            false,
        );
        return false;
    }
    if let Some(left) = state.cooldown_left(id, kind) {
        player.send_system_message(
            config.message(&format!(
                "&cNog even wachten: &7{{a}}{:.1}s&7.",
                ticks_to_seconds(left)
            )),
            false,
        );
        return false;
    }
    true
}

fn start_countdown(
    shared: &Shared,
    config: &Config,
    player: &Player,
    seconds: f64,
    destination: Destination,
) {
    let (uuid, id) = uuid_key(player);
    let mut state = shared.state();
    if let Some(old) = state.countdowns.remove(&id) {
        release_search(player, &old.destination);
    }
    let total_ticks = seconds_to_ticks(seconds).max(1);
    let end_tick = state.tick + total_ticks;
    state.countdowns.insert(
        id,
        Countdown {
            uuid,
            start: player.get_position(),
            end_tick,
            total_ticks,
            destination,
        },
    );
    drop(state);
    player.send_system_message(
        config.message(&format!(
            "Teleporteren over {{a}}{seconds:.0}s&7. {{p}}Niet bewegen&7!"
        )),
        false,
    );
}

fn start_rtp(shared: &Shared, config: &Config, player: &Player) {
    let (_, id) = uuid_key(player);
    if !may_teleport(&shared.state(), config, player, &id, CooldownKind::Rtp) {
        return;
    }
    start_countdown(
        shared,
        config,
        player,
        config.rtp.warmup_seconds,
        Destination::Rtp(RtpSearch::default()),
    );
    player.send_system_message(config.message("Een veilige plek wordt gezocht..."), false);
}

fn start_home(shared: &Shared, config: &Config, player: &Player, name: &str) {
    let (_, id) = uuid_key(player);
    let home = {
        let state = shared.state();
        if !may_teleport(&state, config, player, &id, CooldownKind::Home) {
            return;
        }
        state
            .homes
            .get(&id)
            .and_then(|homes| homes.get(name))
            .cloned()
    };
    let Some(home) = home else {
        player.send_system_message(
            config.message(&format!("&cJe hebt geen home &f{name}&c.")),
            false,
        );
        return;
    };
    start_countdown(
        shared,
        config,
        player,
        config.homes.warmup_seconds,
        Destination::Home(name.to_string(), home),
    );
}

fn valid_home_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_HOME_NAME_LENGTH
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn set_home(shared: &Shared, config: &Config, player: &Player, name: &str) {
    if !valid_home_name(name) {
        player.send_system_message(
            config.message(&format!(
                "&cGebruik maximaal {MAX_HOME_NAME_LENGTH} letters, cijfers, _ of -."
            )),
            false,
        );
        return;
    }
    let (_, id) = uuid_key(player);
    let position = player.get_position();
    let home = Home {
        world: player.get_world().get_dimension(),
        x: position.0,
        y: position.1,
        z: position.2,
        yaw: player.get_yaw(),
        pitch: player.get_pitch(),
    };
    let mut state = shared.state();
    let homes = state.homes.entry(id).or_default();
    if !homes.contains_key(name) && homes.len() >= config.homes.max_homes {
        drop(state);
        player.send_system_message(
            config.message(&format!(
                "&cJe hebt al het maximum van {{a}}{}&c homes.",
                config.homes.max_homes
            )),
            false,
        );
        return;
    }
    let replaced = homes.insert(name.to_string(), home).is_some();
    shared.save_homes(&state);
    drop(state);
    let verb = if replaced { "verplaatst" } else { "gezet" };
    player.send_system_message(
        config.message(&format!("Home {{a}}{name}&7 {verb}.")),
        false,
    );
}

fn delete_home(shared: &Shared, config: &Config, player: &Player, name: &str) -> bool {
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
        format!("Home {{a}}{name}&7 verwijderd.")
    } else {
        format!("&cJe hebt geen home &f{name}&c.")
    };
    player.send_system_message(config.message(&message), false);
    removed
}

// ---------------------------------------------------------------------------------------------
// Homes menu
// ---------------------------------------------------------------------------------------------

fn menu_screen(rows: usize) -> Screen {
    match rows {
        1 => Screen::Generic9x1,
        2 => Screen::Generic9x2,
        3 => Screen::Generic9x3,
        4 => Screen::Generic9x4,
        5 => Screen::Generic9x5,
        _ => Screen::Generic9x6,
    }
}

fn open_homes_menu(shared: &Shared, config: &Config, player: &Player) {
    let (_, id) = uuid_key(player);
    let homes: Vec<(String, Home)> = shared
        .state()
        .homes
        .get(&id)
        .map(|homes| homes.iter().map(|(n, h)| (n.clone(), h.clone())).collect())
        .unwrap_or_default();
    if homes.is_empty() {
        player.send_system_message(
            config.message("Je hebt nog geen homes. Gebruik {a}/sethome <naam>&7."),
            false,
        );
        return;
    }
    let rows = config
        .homes
        .max_homes
        .div_ceil(9)
        .max(homes.len().div_ceil(9));
    let title = config.plain(&format!(
        "{{p}}&lJouw homes &8({}/{})",
        homes.len(),
        config.homes.max_homes
    ));
    let gui = Gui::new(menu_screen(rows), title);
    gui.set_allow_grab_items(false);
    gui.set_allow_put_items(false);
    for (slot, (name, home)) in homes.iter().enumerate() {
        let item = ItemStack::new(&format!("minecraft:{}_bed", BEDS[slot % BEDS.len()]), 1);
        let label = config.plain(&format!("{{a}}&l{name}")).italic(false);
        item.set_custom_name(Some(label));
        let world = home
            .world
            .strip_prefix("minecraft:")
            .unwrap_or(&home.world)
            .replace('_', " ");
        let lore = [
            format!("&7Wereld: &f{world}"),
            format!(
                "&7Positie: &f{} {} {}",
                home.x.floor(),
                home.y.floor(),
                home.z.floor()
            ),
            String::new(),
            "{a}Klik &7om te teleporteren".to_string(),
            "{a}Shift-rechtsklik &7om te verwijderen".to_string(),
        ]
        .iter()
        .map(|line| config.plain(line).italic(false))
        .collect::<Vec<_>>();
        item.set_lore(lore);
        gui.set_item(slot as u32, item);
    }
    player.open_gui(gui);
    // Set after opening: opening closes the previous menu, which clears its entry.
    shared
        .state()
        .open_menus
        .insert(id, homes.into_iter().map(|(name, _)| name).collect());
}

struct MenuClickHandler(Arc<Shared>);

impl EventHandler<InventoryClickEvent> for MenuClickHandler {
    fn handle(
        &self,
        _server: Server,
        mut event: EventData<InventoryClickEvent>,
    ) -> EventData<InventoryClickEvent> {
        let (uuid, id) = uuid_key(&event.player);
        let home = {
            let state = self.0.state();
            let Some(names) = state.open_menus.get(&id) else {
                return event;
            };
            usize::try_from(event.slot)
                .ok()
                .and_then(|slot| names.get(slot))
                .cloned()
        };
        // Nothing in the homes menu can be moved.
        event.cancelled = true;
        let Some(home) = home else {
            return event;
        };
        let delete = matches!(event.click_type, ClickType::ShiftRight);
        let shared = Arc::clone(&self.0);
        // Act on the next tick, outside the click handling.
        schedule_delayed_task(1, move |server| {
            let Some(player) = server.get_player_by_uuid(uuid) else {
                return;
            };
            let config = shared.config();
            if delete {
                delete_home(&shared, &config, &player, &home);
                open_homes_menu(&shared, &config, &player);
                if shared
                    .state()
                    .homes
                    .get(&uuid.to_string())
                    .is_none_or(BTreeMap::is_empty)
                {
                    player.close_inventory();
                }
            } else {
                player.close_inventory();
                start_home(&shared, &config, &player, &home);
            }
        });
        event
    }
}

struct MenuCloseHandler(Arc<Shared>);

impl EventHandler<InventoryCloseEvent> for MenuCloseHandler {
    fn handle(
        &self,
        _server: Server,
        event: EventData<InventoryCloseEvent>,
    ) -> EventData<InventoryCloseEvent> {
        let (_, id) = uuid_key(&event.player);
        self.0.state().open_menus.remove(&id);
        event
    }
}

// ---------------------------------------------------------------------------------------------
// Teleport requests
// ---------------------------------------------------------------------------------------------

fn send_request(
    shared: &Shared,
    config: &Config,
    server: &Server,
    player: &Player,
    target_name: &str,
    here: bool,
) {
    let Some(target) = server.get_player_by_name(target_name) else {
        player.send_system_message(
            config.message(&format!("&cSpeler &f{target_name}&c is niet online.")),
            false,
        );
        return;
    };
    let (from, from_id) = uuid_key(player);
    let (_, target_id) = uuid_key(&target);
    if from_id == target_id {
        player.send_system_message(config.message("&cDat ben je zelf."), false);
        return;
    }
    {
        let mut state = shared.state();
        // The sender travels for /tpa, so check them now; /tpahere is checked on accept.
        if !here && !may_teleport(&state, config, player, &from_id, CooldownKind::Tpa) {
            return;
        }
        let expires = state.tick + seconds_to_ticks(config.tpa.expire_seconds);
        let requests = state.requests.entry(target_id).or_default();
        requests.retain(|request| request.from.to_string() != from_id);
        requests.push(TpaRequest {
            from,
            from_name: player.get_name(),
            here,
            expires,
        });
    }

    let name = player.get_name();
    let what = if here {
        format!("{{a}}{name}&7 vraagt of jij naar {{a}}{name}&7 toe wilt teleporteren.")
    } else {
        format!("{{a}}{name}&7 wil naar {{p}}jou&7 teleporteren.")
    };
    let accept = config
        .plain("&a&l[ACCEPT]")
        .click_run_command(&format!("/tpaccept {name}"))
        .hover_show_text(config.plain("&aKlik om te accepteren"));
    let deny = config
        .plain("&c&l[DENY]")
        .click_run_command(&format!("/tpdeny {name}"))
        .hover_show_text(config.plain("&cKlik om te weigeren"));
    let message = config
        .message(&what)
        .add_child(config.plain("\n"))
        .add_child(accept)
        .add_child(config.plain(" "))
        .add_child(deny)
        .add_child(config.plain(&format!(
            " &8(verloopt over {:.0}s)",
            config.tpa.expire_seconds
        )));
    target.send_system_message(message, false);
    target.play_sound(Sound::BlockNoteBlockPling, SoundCategory::Players, 1.0, 1.5);
    player.send_system_message(
        config.message(&format!(
            "Verzoek gestuurd naar {{a}}{}&7.",
            target.get_name()
        )),
        false,
    );
}

fn answer_request(
    shared: &Shared,
    config: &Config,
    server: &Server,
    player: &Player,
    from_name: Option<String>,
    accept: bool,
) {
    let (_, id) = uuid_key(player);
    let request = {
        let mut state = shared.state();
        let tick = state.tick;
        let requests = state.requests.entry(id.clone()).or_default();
        requests.retain(|request| request.expires > tick);
        let index = match &from_name {
            Some(name) => requests
                .iter()
                .rposition(|request| request.from_name.eq_ignore_ascii_case(name)),
            None => requests.len().checked_sub(1),
        };
        index.map(|index| requests.remove(index))
    };
    let Some(request) = request else {
        player.send_system_message(
            config.message("&cJe hebt geen open teleportverzoek."),
            false,
        );
        return;
    };
    let Some(sender) = server.get_player_by_uuid(request.from) else {
        player.send_system_message(
            config.message(&format!("&c{} is niet meer online.", request.from_name)),
            false,
        );
        return;
    };
    if !accept {
        player.send_system_message(
            config.message(&format!(
                "Verzoek van {{a}}{}&7 geweigerd.",
                request.from_name
            )),
            false,
        );
        sender.send_system_message(
            config.message(&format!(
                "&c{} heeft je verzoek geweigerd.",
                player.get_name()
            )),
            false,
        );
        return;
    }
    // The traveller goes to the other player's position at the end of the countdown.
    let (traveller, destination) = if request.here {
        (player, &sender)
    } else {
        (&sender, player)
    };
    let (_, traveller_id) = uuid_key(traveller);
    if !may_teleport(
        &shared.state(),
        config,
        traveller,
        &traveller_id,
        CooldownKind::Tpa,
    ) {
        if !std::ptr::eq(traveller, player) {
            player.send_system_message(
                config.message(&format!(
                    "&c{} kan nu niet teleporteren.",
                    traveller.get_name()
                )),
                false,
            );
        }
        return;
    }
    let (_, destination_id) = uuid_key(destination);
    player.send_system_message(
        config.message(&format!(
            "Verzoek van {{a}}{}&7 geaccepteerd.",
            request.from_name
        )),
        false,
    );
    sender.send_system_message(
        config.message(&format!(
            "{{a}}{}&7 heeft je verzoek geaccepteerd.",
            player.get_name()
        )),
        false,
    );
    start_countdown(
        shared,
        config,
        traveller,
        config.tpa.warmup_seconds,
        Destination::Player(destination_id, destination.get_name()),
    );
}

// ---------------------------------------------------------------------------------------------
// Combat
// ---------------------------------------------------------------------------------------------

struct DamageHandler(Arc<Shared>);

impl EventHandler<EntityDamageByEntityEvent> for DamageHandler {
    fn handle(
        &self,
        server: Server,
        event: EventData<EntityDamageByEntityEvent>,
    ) -> EventData<EntityDamageByEntityEvent> {
        if event.cancelled || event.entity_id == event.damager_id {
            return event;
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
        let Some(victim) = victim else {
            return event;
        };
        if attacker.is_none() && !config.combat.tag_on_mob_damage {
            return event;
        }
        tag(&self.0, &config, &victim);
        if let Some(attacker) = attacker {
            tag(&self.0, &config, &attacker);
        }
        event
    }
}

fn tag(shared: &Shared, config: &Config, player: &Player) {
    let (uuid, id) = uuid_key(player);
    let mut state = shared.state();
    let was_in_combat = state.combat_left(&id).is_some();
    let end = state.tick + seconds_to_ticks(config.combat.seconds);
    state.combat.insert(id, (uuid, end));
    drop(state);
    if !was_in_combat {
        player.send_system_message(
            config.message(&format!(
                "&cJe bent in combat! &7Niet uitloggen of teleporteren voor {{a}}{:.0}s&7.",
                config.combat.seconds
            )),
            false,
        );
    }
}

struct LeaveHandler(Arc<Shared>);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerLeaveEvent>,
    ) -> EventData<PlayerLeaveEvent> {
        let (_, id) = uuid_key(&event.player);
        let mut state = self.0.state();
        if let Some(countdown) = state.countdowns.remove(&id) {
            release_search(&event.player, &countdown.destination);
        }
        state.combat.remove(&id);
        state.open_menus.remove(&id);
        state.requests.remove(&id);
        event
    }
}

struct DeathHandler(Arc<Shared>);

impl EventHandler<PlayerDeathEvent> for DeathHandler {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerDeathEvent>,
    ) -> EventData<PlayerDeathEvent> {
        let (_, id) = uuid_key(&event.player);
        let mut state = self.0.state();
        if let Some(countdown) = state.countdowns.remove(&id) {
            release_search(&event.player, &countdown.destination);
        }
        state.combat.remove(&id);
        event
    }
}

// ---------------------------------------------------------------------------------------------
// Tick
// ---------------------------------------------------------------------------------------------

struct TickHandler(Arc<Shared>);

enum Outcome {
    Waiting,
    Cancelled(&'static str),
    Failed,
    Teleport(Position, Option<(f32, f32)>, World),
}

impl EventHandler<ServerTickEndEvent> for TickHandler {
    fn handle(
        &self,
        server: Server,
        event: EventData<ServerTickEndEvent>,
    ) -> EventData<ServerTickEndEvent> {
        let config = self.0.config();
        let mut state = self.0.state();
        state.tick += 1;
        let tick = state.tick;
        let show = tick.is_multiple_of(config.actionbar_interval_ticks);

        tick_combat(&mut state, &config, &server, show);
        tick_requests(&mut state, &config, &server);

        let ids: Vec<String> = state.countdowns.keys().cloned().collect();
        for id in ids {
            let Some(countdown) = state.countdowns.get(&id) else {
                continue;
            };
            let Some(player) = server.get_player_by_uuid(countdown.uuid) else {
                state.countdowns.remove(&id);
                continue;
            };
            let outcome = tick_countdown(&mut state, &config, &server, &player, &id, show);
            match outcome {
                Outcome::Waiting => {}
                Outcome::Cancelled(reason) => {
                    if let Some(countdown) = state.countdowns.remove(&id) {
                        release_search(&player, &countdown.destination);
                    }
                    player.show_actionbar(config.plain(&format!("&c{reason}")));
                    player.send_system_message(
                        config.message(&format!("&cTeleport geannuleerd: {reason}")),
                        false,
                    );
                }
                Outcome::Failed => {
                    if let Some(countdown) = state.countdowns.remove(&id) {
                        release_search(&player, &countdown.destination);
                    }
                    player.send_system_message(
                        config.message("&cGeen veilige plek gevonden. Probeer het nog eens."),
                        false,
                    );
                }
                Outcome::Teleport(position, rotation, world) => {
                    let Some(countdown) = state.countdowns.remove(&id) else {
                        continue;
                    };
                    let kind = match countdown.destination {
                        Destination::Rtp(_) => CooldownKind::Rtp,
                        Destination::Home(..) => CooldownKind::Home,
                        Destination::Player(..) => CooldownKind::Tpa,
                    };
                    let cooldown = match kind {
                        CooldownKind::Rtp => config.rtp.cooldown_seconds,
                        CooldownKind::Home => config.homes.cooldown_seconds,
                        CooldownKind::Tpa => config.tpa.cooldown_seconds,
                    };
                    state
                        .cooldowns
                        .insert((id.clone(), kind), tick + seconds_to_ticks(cooldown));
                    // Teleporting fires events; don't hold the state lock across it.
                    drop(state);
                    let from = player.get_position();
                    player.get_world().play_sound(
                        Sound::EntityEndermanTeleport,
                        SoundCategory::Players,
                        from,
                        1.0,
                        1.0,
                    );
                    let (yaw, pitch) = rotation.unzip();
                    world.play_sound(
                        Sound::EntityEndermanTeleport,
                        SoundCategory::Players,
                        position,
                        1.0,
                        1.0,
                    );
                    if let Destination::Rtp(search) = &countdown.destination
                        && let Some((_, (cx, cz), true)) = search.found
                    {
                        // Kept loaded for the countdown; unforce after the player is there.
                        let (cx, cz) = (cx, cz);
                        schedule_delayed_task(40, {
                            let dimension = world.get_dimension();
                            move |server| {
                                if let Some(world) = find_world(&server, &dimension) {
                                    world.set_chunk_force_loaded(cx, cz, false);
                                }
                            }
                        });
                    }
                    player.teleport(position, yaw, pitch, world);
                    player.show_actionbar(config.plain("{a}&l✦ Geteleporteerd!"));
                    let message = match &countdown.destination {
                        Destination::Rtp(_) => format!(
                            "Geteleporteerd naar {{a}}{} {} {}&7.",
                            position.0.floor(),
                            position.1.floor(),
                            position.2.floor()
                        ),
                        Destination::Home(name, _) => {
                            format!("Welkom thuis bij {{a}}{name}&7.")
                        }
                        Destination::Player(_, name) => {
                            format!("Geteleporteerd naar {{a}}{name}&7.")
                        }
                    };
                    player.send_system_message(config.message(&message), false);
                    state = self.0.state();
                }
            }
        }
        event
    }
}

fn tick_combat(state: &mut State, config: &Config, server: &Server, show: bool) {
    let tick = state.tick;
    let total = seconds_to_ticks(config.combat.seconds).max(1);
    let mut ended = Vec::new();
    for (id, &(uuid, end)) in &state.combat {
        if end <= tick {
            ended.push(id.clone());
            if let Some(player) = server.get_player_by_uuid(uuid) {
                player.show_actionbar(config.plain("{a}✔ Je bent niet meer in combat"));
            }
            continue;
        }
        // A countdown can't run in combat; its bar would only flicker against this one.
        if show
            && !state.countdowns.contains_key(id)
            && let Some(player) = server.get_player_by_uuid(uuid)
        {
            {
                let left = end - tick;
                player.show_actionbar(config.plain(&format!(
                    "&c⚔ &lIn combat &8» {} &f{:.1}s",
                    bar(config, left as f64 / total as f64),
                    ticks_to_seconds(left)
                )));
            }
        }
    }
    for id in ended {
        state.combat.remove(&id);
    }
}

fn tick_requests(state: &mut State, config: &Config, server: &Server) {
    let tick = state.tick;
    for requests in state.requests.values_mut() {
        requests.retain(|request| {
            if request.expires > tick {
                return true;
            }
            if let Some(sender) = server.get_player_by_uuid(request.from) {
                sender.send_system_message(
                    config.message("&7Je teleportverzoek is verlopen."),
                    false,
                );
            }
            false
        });
    }
    state.requests.retain(|_, requests| !requests.is_empty());
}

fn tick_countdown(
    state: &mut State,
    config: &Config,
    server: &Server,
    player: &Player,
    id: &str,
    show: bool,
) -> Outcome {
    if state.combat_left(id).is_some() {
        return Outcome::Cancelled("je bent in combat");
    }
    let tick = state.tick;
    let Some(countdown) = state.countdowns.get(id) else {
        return Outcome::Waiting;
    };
    let position = player.get_position();
    let (dx, dy, dz) = (
        position.0 - countdown.start.0,
        position.1 - countdown.start.1,
        position.2 - countdown.start.2,
    );
    if dx * dx + dy * dy + dz * dz > config.cancel_move_distance * config.cancel_move_distance {
        return Outcome::Cancelled("je bewoog");
    }
    let (end_tick, total_ticks) = (countdown.end_tick, countdown.total_ticks);

    if config.countdown_particles && tick.is_multiple_of(2) {
        player.get_world().spawn_particle(
            Particle::Portal,
            (position.0, position.1 + 1.0, position.2),
            (0.4, 0.8, 0.4),
            0.6,
            12,
        );
    }

    let is_rtp = matches!(countdown.destination, Destination::Rtp(_));
    if is_rtp && let Some(outcome) = advance_search(state, config, server, id) {
        return outcome;
    }
    let Some(countdown) = state.countdowns.get(id) else {
        return Outcome::Waiting;
    };

    if tick < end_tick {
        if show {
            let left = end_tick - tick;
            player.show_actionbar(config.plain(&format!(
                "{{p}}✦ {{a}}&lTeleporteren &8» {} &f{:.1}s &8| &7niet bewegen",
                bar(config, 1.0 - left as f64 / total_ticks as f64),
                ticks_to_seconds(left)
            )));
        }
        return Outcome::Waiting;
    }

    match &countdown.destination {
        Destination::Rtp(search) => match search.found {
            Some((position, _, _)) => rtp_world(server, config).map_or(Outcome::Failed, |world| {
                Outcome::Teleport(position, None, world)
            }),
            None => {
                if show {
                    player.show_actionbar(
                        config.plain("{p}✦ {a}&lVeilige plek zoeken... &8| &7niet bewegen"),
                    );
                }
                Outcome::Waiting
            }
        },
        Destination::Home(name, home) => match find_world(server, &home.world) {
            Some(world) => Outcome::Teleport(
                (home.x, home.y, home.z),
                Some((home.yaw, home.pitch)),
                world,
            ),
            None => {
                warn!(home = %name, world = %home.world, "Home world is not loaded");
                Outcome::Cancelled("de wereld van deze home bestaat niet")
            }
        },
        Destination::Player(destination_id, _) => {
            let destination = server
                .get_all_players()
                .into_iter()
                .find(|other| other.get_id().to_string() == *destination_id);
            match destination {
                Some(destination) => {
                    Outcome::Teleport(destination.get_position(), None, destination.get_world())
                }
                None => Outcome::Cancelled("de andere speler is offline"),
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Random teleport search
// ---------------------------------------------------------------------------------------------

/// Releases chunks a search force-loaded.
fn release_search(player: &Player, destination: &Destination) {
    let Destination::Rtp(search) = destination else {
        return;
    };
    let world = player.get_world();
    for probe in &search.probes {
        if probe.forced {
            world.set_chunk_force_loaded(probe.chunk.0, probe.chunk.1, false);
        }
    }
    if let Some((_, (cx, cz), true)) = search.found {
        world.set_chunk_force_loaded(cx, cz, false);
    }
}

/// One step of the search. Returns `Failed` once every attempt is used up.
fn advance_search(
    state: &mut State,
    config: &Config,
    server: &Server,
    id: &str,
) -> Option<Outcome> {
    let Some(world) = rtp_world(server, config) else {
        return Some(Outcome::Failed);
    };
    let tick = state.tick;
    let Some(Countdown {
        destination: Destination::Rtp(search),
        ..
    }) = state.countdowns.get_mut(id)
    else {
        return None;
    };
    if search.found.is_some() {
        return None;
    }
    let mut probes = std::mem::take(&mut search.probes);
    let attempts = search.attempts;

    // Check the chunks that were requested earlier.
    let mut found = None;
    let mut index = 0;
    while index < probes.len() {
        let probe = &probes[index];
        let (cx, cz) = probe.chunk;
        if found.is_none()
            && let Some(chunk) = world.get_chunk(cx, cz)
        {
            let spot = find_safe_spot(state, config, &world, &chunk, cx, cz);
            let probe = probes.swap_remove(index);
            match spot {
                Some(position) => {
                    // Keep the chunk until the teleport so it can't unload in between.
                    found = Some((position, probe.chunk, probe.forced));
                }
                None => {
                    if probe.forced {
                        world.set_chunk_force_loaded(cx, cz, false);
                    }
                }
            }
            continue;
        }
        if tick.saturating_sub(probe.started) > config.rtp.chunk_timeout_ticks {
            let probe = probes.swap_remove(index);
            if probe.forced {
                world.set_chunk_force_loaded(cx, cz, false);
            }
            continue;
        }
        index += 1;
    }

    if let Some(found) = found {
        for probe in probes {
            if probe.forced {
                world.set_chunk_force_loaded(probe.chunk.0, probe.chunk.1, false);
            }
        }
        if let Some(Countdown {
            destination: Destination::Rtp(search),
            ..
        }) = state.countdowns.get_mut(id)
        {
            search.found = Some(found);
        }
        return None;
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
    if let Some(Countdown {
        destination: Destination::Rtp(search),
        ..
    }) = state.countdowns.get_mut(id)
    {
        search.probes = probes;
        search.attempts = attempts;
    }
    exhausted.then_some(Outcome::Failed)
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
            if feet.0 && head.0 {
                return Some((f64::from(x) + 0.5, f64::from(y + 1), f64::from(z) + 0.5));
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
