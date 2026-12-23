//! The Jeff's Survival lobby, inside one Pumpkin server.
//!
//! The hub world is a protected lobby. The test world is the sandbox: creative, with operator
//! commands that only work there. Every other world is survival, where nobody has any
//! permissions. The `/hub` countdown, the join and leave broadcasts and sending a player back to
//! the world they left from happen here.
//!
//! The survival inventory never mixes with the hub items: before a player enters the hub their
//! inventory, armour, off hand, position, game mode, health, food, experience and effects are
//! written to `snapshots/<uuid>.json` (and read back to check nothing got lost). Only then is
//! anything cleared. A snapshot file on disk means "this player is on the hub", so the state
//! survives restarts and crashes. Leaving the hub restores the snapshot and keeps the old file
//! as `<uuid>.last.json`.

mod components;
mod effects;

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use pumpkin_plugin_api::{
    Context, Dimension, EntityType, Plugin, PluginMetadata, Screen, Server,
    command::{Command, CommandError, CommandSender, ConsumedArgs},
    commands::CommandHandler,
    common::{BlockPos, GameMode, NamedColor, Position, RgbColor},
    data_components::DataComponent,
    events_wit::InteractAction,
    events::{EventRef, 
        BlockBreakEvent, BlockPlaceEvent, EntityChangeBlockEvent, EntityDamageByEntityEvent, EntityDamageEvent,
        EntityPickupItemEvent, EventHandler, EventPriority, FoodLevelChangeEvent,
        InventoryClickEvent, InventoryCloseEvent, PlayerChatEvent,
        PlayerCommandPreprocessEvent, PlayerDropItemEvent, PlayerInteractEntityEvent,
        PlayerInteractEvent, PlayerJoinEvent, PlayerLeaveEvent, PlayerSwapHandsEvent,
        PlayerToggleFlightEvent, ServerTickEndEvent,
        PlayerChangeWorldEvent, PlayerDeathEvent, PlayerPermissionCheckEvent, PlayerRespawnEvent,
    },
    gui::Gui,
    item_stack::ItemStack,
    particles::Particle,
    permission::{self, PermissionLevel},
    player::Player,
    scheduler::schedule_delayed_task,
    scoreboard::{DisplaySlot, NumberFormat, RenderType},
    text::TextComponent,
    wit::pumpkin::plugin::{
        java_packets::{CHeadRot, CUpdateEntityRot, ClientboundPacket},
        server::CommandSender as ServerCommandSender,
        sounds::{Sound, SoundCategory},
        status_effect::StatusEffectInstance,
        uuid::Uuid,
    },
    world::World,
};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

const PLUGIN_NAME: &str = "pumpkin-hub";
const SIDEBAR: &str = "hub_sidebar";
/// Ticks after a teleport before the world a player is in is trusted again.
const TELEPORT_GRACE_TICKS: u64 = 100;
/// Ticks between two uses of a hub item, so one click that fires two interact events counts once.
const ITEM_USE_DEBOUNCE_TICKS: u64 = 4;
const MAIN_SLOTS: u8 = 36;
const LAST_SERVER_SURVIVAL: &str = "survival";
const LAST_SERVER_LOBBY: &str = "lobby";

// Proxy commands.
const DEFAULT_WHITE: u32 = 0xFF_FF_FF;
/// The theme colour, `#ff69b4`.
const DEFAULT_PINK: u32 = 0xFF_69_B4;
const ERROR_RED: u32 = 0xFF_55_55;
/// `network-styling.properties`: countdown.seconds.
const COUNTDOWN_SECONDS: u64 = 5;
/// `network-styling.properties`: combat.seconds.
const COMBAT_SECONDS: u64 = 10;
/// The proxy cancels the countdown once the squared distance moved exceeds this.
const MOVE_CANCEL_DISTANCE_SQ: f64 = 1.0E-4;

// Portal.
const PORTAL_COOLDOWN_TICKS: u64 = 100;
const SPAWN_PARTICLE_Y: f64 = 0.8;

// DeluxeHub.
/// `tryCooldown(..., 3L)` of the world protection messages.
const PROTECTION_MESSAGE_COOLDOWN_TICKS: u64 = 60;
/// `tryCooldown(..., LAUNCHPAD, 1L)`.
const LAUNCHPAD_COOLDOWN_TICKS: u64 = 20;
/// Join actions and the firework run 3 ticks after the join.
const JOIN_ACTION_DELAY_TICKS: u64 = 3;
/// AutoBroadcast's first run, before the configured delay repeats.
const ANNOUNCEMENT_FIRST_DELAY_TICKS: u64 = 60;
/// `TextUtil.centerText`.
const CENTER_TOTAL_WIDTH: usize = 60;
/// Firework colours: Bukkit's `Color.AQUA`, `RED`, `TEAL` and `WHITE`.
const FIREWORK_COLORS: [u32; 4] = [0x00_FF_FF, 0xFF_00_00, 0x00_80_80, 0xFF_FF_FF];

// ---------------------------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    /// Name of the hub world folder inside the server's world folder.
    world: String,
    /// Where every hub join ends: DeluxeHub's spawn, in front of the globe, as players saw it.
    spawn: Spot,
    /// DeluxeHub's lobby location, where falling into the void takes you.
    lobby_spawn: Spot,
    /// The lobby server's `max-players`, shown on the sidebar.
    hub_max_players: u32,
    /// Survival world used when a snapshot names a world that doesn't exist.
    survival_world: String,
    prefix: String,
    title: String,
    subtitle: String,
    items: ItemsConfig,
    selector: SelectorConfig,
    double_jump: DoubleJumpConfig,
    launchpad: LaunchpadConfig,
    sidebar: SidebarConfig,
    announcements: AnnouncementsConfig,
    /// DeluxeHub's `command_block`: whole commands, as typed.
    blocked_commands: Vec<String>,
    /// DeluxeHub's `anti_swear`.
    blocked_words: Vec<String>,
    /// Commands of the survival server, unknown on the lobby server.
    survival_commands: Vec<String>,
    /// Hub time of day (`seasonal.night-time` of the old lobby); the clock stands still there.
    time_of_day: u64,
    /// Keeps it snowing in the hub; the hub chunks need a snowy biome for the snow to show.
    snowfall: bool,
    globe: GlobeConfig,
    /// The second globe, which leads to the test world. The plugin summons it itself.
    test_globe: TestGlobeConfig,
    npcs: Vec<NpcConfig>,
    npc_look_range: f64,
    /// Creative world to test builds and farms, reached from the server selector.
    test_world: TestWorldConfig,
    /// Further survival worlds with their own entry in the server selector. Players keep one
    /// inventory across them and return to where they last were in each.
    extra_worlds: Vec<ExtraWorld>,
    messages: Messages,
}

#[derive(Clone, Serialize, Deserialize)]
struct ExtraWorld {
    /// World folder inside the server's world folder.
    world: String,
    /// Where a player arrives the first time.
    spawn: Spot,
    entry: SelectorEntry,
}

/// The main survival world, as opposed to the folder name of an extra one.
const MAIN_GROUP: &str = "";

/// `entered_tick` of a player on the way out of the test world: long enough ago to be restored.
const LEAVING_TEST_WORLD: u64 = 0;

/// The test globe is in another chunk than the main one; its old entities load first.
const TEST_GLOBE_DELAY_TICKS: u64 = 60;

/// Texture of minecraft-heads.com's "Mars" head.
const MARS_SKIN: &str = "eyJ0ZXh0dXJlcyI6eyJTS0lOIjp7InVybCI6Imh0dHA6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1cmUvZDM3ODU3ZTE2OWVkMzdiMjQ4OTVjM2ZkZTQyNjJkYWU2ZTg3NDI4NjFlYjczZWRhMTU0M2NiNGMwM2E2N2UzIn19fQ==";

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct TestWorldConfig {
    enabled: bool,
    /// World folder inside the server's world folder; its `world_gen_settings.dat` sets the seed.
    world: String,
    spawn: Spot,
    entry: SelectorEntry,
}

impl Default for TestWorldConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            world: "testworld".into(),
            // Classic flat: bedrock, two dirt and grass from the bottom at -64.
            spawn: Spot {
                x: 0.5,
                y: -60.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
            },
            entry: SelectorEntry {
                slot: 15,
                material: "minecraft:command_block".into(),
                name: "&6&lSandbox".into(),
                lore: vec![
                    "&7Creative world to test builds and farms.".into(),
                    "&8Click to teleport.".into(),
                ],
            },
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Spot {
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct HubItem {
    slot: u8,
    material: String,
    name: String,
    lore: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct ItemsConfig {
    info: HubItem,
    /// Lines sent when the info item is used.
    info_messages: Vec<String>,
    selector: HubItem,
    hider_shown: HubItem,
    hider_hidden: HubItem,
    hider_cooldown_seconds: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct SelectorConfig {
    title: String,
    rows: usize,
    filler: String,
    entries: Vec<SelectorEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct SelectorEntry {
    slot: u32,
    material: String,
    name: String,
    lore: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct DoubleJumpConfig {
    enabled: bool,
    power: f64,
    power_y: f64,
    cooldown_seconds: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct LaunchpadConfig {
    enabled: bool,
    plate: String,
    base: String,
    power: f64,
    power_y: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct SidebarConfig {
    enabled: bool,
    title: String,
    lines: Vec<String>,
    refresh_ticks: u64,
    /// DeluxeHub's display delay after joining the server.
    join_delay_ticks: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct AnnouncementsConfig {
    enabled: bool,
    delay_seconds: u64,
    required_players: usize,
    /// One list of MiniMessage lines per announcement, sent in turn.
    messages: Vec<Vec<String>>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct GlobeConfig {
    item: String,
    title: String,
    subtitle: String,
    interaction: String,
    /// The old lobby's `globe_base_y`.
    base_y: f64,
    title_y_offset: f64,
    subtitle_y_offset: f64,
    click_y_offset: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct TestGlobeConfig {
    enabled: bool,
    x: f64,
    z: f64,
    /// Texture value of the player head, a planet skin.
    skin_value: String,
    title: String,
    title_color: String,
    subtitle: String,
    /// The entities, with uuids of their own so a restart finds them again.
    entities: GlobeConfig,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct NpcConfig {
    name: String,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    skin_value: String,
    skin_signature: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Messages {
    cooldown: String,
    double_jump_cooldown: String,
    hider_hidden: String,
    hider_shown: String,
    command_blocked: String,
    pvp: String,
    item_pickup: String,
    anti_swear_blocked: String,
    anti_swear_notify: String,
}

impl Default for Spot {
    fn default() -> Self {
        Self {
            x: 8.5,
            y: 1.0,
            z: 8.5,
            yaw: 0.0,
            pitch: 0.0,
        }
    }
}

impl Default for HubItem {
    fn default() -> Self {
        Self {
            slot: 0,
            material: "minecraft:stone".into(),
            name: String::new(),
            lore: Vec::new(),
        }
    }
}

impl Default for ItemsConfig {
    fn default() -> Self {
        Self {
            info: HubItem {
                slot: 0,
                material: "minecraft:book".into(),
                name: "&a&lWelcome to Jeff's Survival".into(),
                lore: vec!["&7Right-click for server information and commands.".into()],
            },
            info_messages: vec![
                "&r".into(),
                "&a&lWelcome to Jeff's Survival".into(),
                "&r".into(),
                "&7Welcome to Jeff's Survival! Explore, build and enjoy your adventure."
                    .into(),
                "&r".into(),
            ],
            selector: HubItem {
                slot: 4,
                material: "minecraft:nether_star".into(),
                name: "&eServer Selector".into(),
                lore: vec!["&7Right-click to open the server selector!".into()],
            },
            hider_shown: HubItem {
                slot: 8,
                material: "minecraft:lime_dye".into(),
                name: "&#ff69b4Players &8&l> &aShown &7(Right-Click)".into(),
                lore: vec!["&7Click to hide all players!".into()],
            },
            hider_hidden: HubItem {
                slot: 8,
                material: "minecraft:gray_dye".into(),
                name: "&#ff69b4Players &8&l> &cHidden &7(Right-Click)".into(),
                lore: vec!["&7Click to show all players!".into()],
            },
            hider_cooldown_seconds: 3,
        }
    }
}

impl Default for SelectorConfig {
    fn default() -> Self {
        Self {
            title: "Jeff's Survival | Servers".into(),
            rows: 3,
            filler: "minecraft:gray_stained_glass_pane".into(),
            entries: vec![SelectorEntry::default()],
        }
    }
}

impl Default for SelectorEntry {
    fn default() -> Self {
        Self {
            slot: 13,
            material: "minecraft:grass_block".into(),
            name: "&aJeff's Survival".into(),
            lore: vec![
                "&7Join the Jeff's Survival world.".into(),
                "&8Click to connect to Survival.".into(),
            ],
        }
    }
}

impl Default for DoubleJumpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            power: 1.0,
            power_y: 0.9,
            cooldown_seconds: 3,
        }
    }
}

impl Default for LaunchpadConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            plate: "minecraft:stone_pressure_plate".into(),
            base: "minecraft:redstone_block".into(),
            power: 3.0,
            power_y: 1.0,
        }
    }
}

impl Default for SidebarConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            title: "<gradient:#ff9ecb:#ff69b4:#ff9ecb:l>Jeff's Survival</gradient> &7({online}/{max})"
                .into(),
            lines: vec![
                "&7&m              ".into(),
                "&e&lPlayer:".into(),
                "  &f{player}".into(),
                String::new(),
                "&7&m              ".into(),
            ],
            refresh_ticks: 200,
            join_delay_ticks: 60,
        }
    }
}

impl Default for AnnouncementsConfig {
    fn default() -> Self {
        let lines = |lines: &[&str]| lines.iter().map(|line| (*line).to_string()).collect();
        Self {
            enabled: false,
            delay_seconds: 60,
            required_players: 1,
            messages: vec![
                lines(&[
                    "<reset>",
                    "<center><yellow><b>ANNOUNCEMENT",
                    "<gray>Rate this plugin 5 stars on Spigot!",
                    "<reset>",
                ]),
                lines(&[
                    "<reset>",
                    "<yellow><b>ANNOUNCEMENT",
                    "<gray>This plugin was created by &eItzSave & ItsLewizzz",
                    "<reset>",
                ]),
                lines(&[
                    "<reset>",
                    "<yellow><b>ANNOUNCEMENT",
                    "<gray>Configure these messages in the <aqua>config.yml",
                    "<reset>",
                ]),
            ],
        }
    }
}

impl Default for GlobeConfig {
    fn default() -> Self {
        Self {
            item: "c7467a94-d439-4298-a272-159a4b1a4bcf".into(),
            title: "a5cf0304-463a-40a2-aff2-b3f133465114".into(),
            subtitle: "54f22416-a425-46b3-bc59-a363fd9890e5".into(),
            interaction: "7daaba4e-1a1a-448d-9545-eabc45ebfed6".into(),
            base_y: 3.495_200_877_005_911,
            title_y_offset: 1.43,
            subtitle_y_offset: 0.98,
            click_y_offset: -0.75,
        }
    }
}

impl Default for TestGlobeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            // Facing the globes from the hub spawn, right is towards negative x.
            x: -3.5,
            z: 11.506_352_600_195_017,
            skin_value: MARS_SKIN.into(),
            title: "Sandbox".into(),
            title_color: "#FF8C42".into(),
            subtitle: "RightClick to join Sandbox".into(),
            entities: GlobeConfig {
                item: "245267bc-92e8-5c42-854d-03426b3e2365".into(),
                title: "ba4a3605-c681-5932-979f-da8c7876fb7d".into(),
                subtitle: "263e9dad-ab9e-5a12-bc23-03fdaf31a63c".into(),
                interaction: "dd0f2b3f-d7c5-540f-8e40-e2af4d0ab143".into(),
                ..GlobeConfig::default()
            },
        }
    }
}

impl Default for NpcConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            x: 0.0,
            y: 0.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            skin_value: String::new(),
            skin_signature: String::new(),
        }
    }
}

impl Default for Messages {
    fn default() -> Self {
        Self {
            cooldown: "&cYou must wait &e{time}s &cbefore doing this again!".into(),
            double_jump_cooldown: "{prefix} &cYou must wait &e{time}s &cto Double Jump again!"
                .into(),
            hider_hidden: "&cPlayer visibility disabled".into(),
            hider_shown: "&aPlayer visibility enabled".into(),
            command_blocked: "{prefix} &cThis command has been restricted".into(),
            pvp: "{prefix} &cYou are not allowed to pvp here.".into(),
            item_pickup: "{prefix} &cYou are not allowed to pickup items.".into(),
            anti_swear_blocked: "{prefix} &cMessage removed by anti-swear systems".into(),
            anti_swear_notify: "{prefix} &c{player} &7attempted to say: &b{word}".into(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let words = |words: &[&str]| words.iter().map(|word| (*word).to_string()).collect();
        Self {
            world: "hub".into(),
            spawn: Spot {
                x: 0.475_6,
                y: -1.0,
                z: 0.503_6,
                yaw: 0.23,
                pitch: -12.29,
            },
            lobby_spawn: Spot {
                x: 0.475_6,
                y: -1.0,
                z: 0.503_6,
                yaw: 0.23,
                pitch: -12.29,
            },
            hub_max_players: 100,
            survival_world: "minecraft:overworld".into(),
            prefix: "&#ff69b4Jeff's Survival &8❙".into(),
            title: "&b&lWELCOME".into(),
            subtitle: "&f{player}".into(),
            items: ItemsConfig::default(),
            selector: SelectorConfig::default(),
            double_jump: DoubleJumpConfig::default(),
            launchpad: LaunchpadConfig::default(),
            sidebar: SidebarConfig::default(),
            announcements: AnnouncementsConfig::default(),
            blocked_commands: words(&[
                "/pl",
                "/plugins",
                "/?",
                "/bukkit:?",
                "/bukkit:plugins",
                "/bukkit:pl",
                "/bukkit:help",
                "/ver",
                "/version",
                "/bukkit:version",
                "/bukkit:ver",
            ]),
            blocked_words: words(&["fuck", "shit", "bitch"]),
            survival_commands: words(&[
                "rtp", "home", "homes", "sethome", "deletehome", "delhome", "tpr", "tpa", "tpdeny",
                "tpcancel",
            ]),
            time_of_day: 12_500,
            snowfall: true,
            test_world: TestWorldConfig::default(),
            extra_worlds: Vec::new(),
            globe: GlobeConfig::default(),
            test_globe: TestGlobeConfig::default(),
            npcs: Vec::new(),
            npc_look_range: 8.0,
            messages: Messages::default(),
        }
    }
}

impl Config {
    fn sanitized(mut self) -> Self {
        self.selector.rows = self.selector.rows.clamp(1, 6);
        self.sidebar.refresh_ticks = self.sidebar.refresh_ticks.clamp(1, 6000);
        self.sidebar.lines.truncate(15);
        self.announcements.delay_seconds = self.announcements.delay_seconds.max(1);
        // DeluxeHub caps both launch powers at 4.
        self.double_jump.power = self.double_jump.power.min(4.0);
        self.double_jump.power_y = self.double_jump.power_y.min(4.0);
        self.launchpad.power = self.launchpad.power.min(4.0);
        self.launchpad.power_y = self.launchpad.power_y.min(4.0);
        for name in &mut self.blocked_commands {
            *name = name.to_lowercase();
        }
        for name in &mut self.survival_commands {
            *name = name.trim_start_matches('/').to_lowercase();
        }
        self
    }

    fn text(&self, text: &str) -> TextComponent {
        TextComponent::from_legacy_string(&colorize(&text.replace("{prefix}", &self.prefix)))
    }
}

fn load_config(data_dir: &Path) -> Config {
    let path = data_dir.join("config.json");
    let config = match fs::read_to_string(&path) {
        Ok(contents) => match serde_json::from_str::<Config>(&contents) {
            Ok(config) => config,
            Err(error) => {
                warn!(path = %path.display(), %error, "Invalid hub config; using defaults");
                return Config::default().sanitized();
            }
        },
        Err(_) => Config::default(),
    };
    // Write back so new options show up in existing configs.
    if let Ok(contents) = serde_json::to_string_pretty(&config)
        && let Err(error) = fs::write(&path, contents)
    {
        warn!(path = %path.display(), %error, "Could not write the hub config");
    }
    config.sanitized()
}

// ---------------------------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------------------------

fn rgb(color: u32) -> RgbColor {
    RgbColor {
        r: (color >> 16) as u8,
        g: (color >> 8) as u8,
        b: color as u8,
    }
}

fn colored(text: &str, color: u32) -> TextComponent {
    TextComponent::text(text).color_rgb(rgb(color))
}

fn hex_code(hex: &str) -> Option<String> {
    let hex = hex.trim_start_matches('#');
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| hex.chars().fold("§x".to_string(), |code, c| format!("{code}§{c}")))
}

fn parse_rgb(hex: &str) -> Option<(f64, f64, f64)> {
    let value = u32::from_str_radix(hex.trim_start_matches('#'), 16).ok()?;
    Some((
        f64::from((value >> 16) & 0xff),
        f64::from((value >> 8) & 0xff),
        f64::from(value & 0xff),
    ))
}

/// `<gradient:#a:#b[:#c...][:styles]>text</gradient>` like Adventure's gradient: one hex colour
/// per character, with the style letters (`l`, `o`, `n`, `m`) applied after every colour.
fn gradient(spec: &str, text: &str) -> String {
    let mut stops = Vec::new();
    let mut styles = String::new();
    for part in spec.split(':') {
        match parse_rgb(part) {
            Some(color) if part.starts_with('#') => stops.push(color),
            _ => styles.push_str(part),
        }
    }
    let chars: Vec<char> = text.chars().collect();
    if stops.is_empty() {
        return text.to_string();
    }
    let mut out = String::new();
    for (index, c) in chars.iter().enumerate() {
        let t = if chars.len() > 1 {
            index as f64 / (chars.len() - 1) as f64
        } else {
            0.0
        };
        let (r, g, b) = if stops.len() == 1 {
            stops[0]
        } else {
            let scaled = t * (stops.len() - 1) as f64;
            let segment = (scaled.floor() as usize).min(stops.len() - 2);
            let local = scaled - segment as f64;
            let (from, to) = (stops[segment], stops[segment + 1]);
            (
                from.0 + (to.0 - from.0) * local,
                from.1 + (to.1 - from.1) * local,
                from.2 + (to.2 - from.2) * local,
            )
        };
        let hex = format!(
            "{:02x}{:02x}{:02x}",
            r.round() as u8,
            g.round() as u8,
            b.round() as u8
        );
        out.push_str(&hex_code(&hex).unwrap_or_default());
        for style in styles.chars() {
            out.push('§');
            out.push(style);
        }
        out.push(*c);
    }
    out
}

/// `&` codes, `&#rrggbb` and `<gradient:...>...</gradient>` to section-sign codes.
fn colorize(text: &str) -> String {
    let mut text = text.to_string();
    while let Some(start) = text.find("<gradient:") {
        let Some(spec_end) = text[start..].find('>').map(|i| start + i) else {
            break;
        };
        let Some(end) = text[spec_end..].find("</gradient>").map(|i| spec_end + i) else {
            break;
        };
        let spec = text[start + "<gradient:".len()..spec_end].to_string();
        let inner = text[spec_end + 1..end].to_string();
        text.replace_range(start..end + "</gradient>".len(), &gradient(&spec, &inner));
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(index) = rest.find("&#") {
        out.push_str(&rest[..index]);
        match rest.get(index + 2..index + 8).and_then(hex_code) {
            Some(code) => {
                out.push_str(&code);
                rest = &rest[index + 8..];
            }
            None => {
                out.push_str("&#");
                rest = &rest[index + 2..];
            }
        }
    }
    out.push_str(rest);
    out.replace('&', "§")
}

/// The MiniMessage tags DeluxeHub's announcements use, to section-sign codes. `&` stays as it
/// is: MiniMessage doesn't read legacy codes.
fn mini_message(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('>').map(|i| start + i) else {
            out.push_str(&rest[start..]);
            return out;
        };
        let tag = &rest[start + 1..end];
        let code = match tag {
            "reset" => Some("§r".to_string()),
            "b" | "bold" => Some("§l".into()),
            "i" | "italic" | "em" => Some("§o".into()),
            "u" | "underlined" => Some("§n".into()),
            "st" | "strikethrough" => Some("§m".into()),
            "black" => Some("§0".into()),
            "dark_blue" => Some("§1".into()),
            "dark_green" => Some("§2".into()),
            "dark_aqua" => Some("§3".into()),
            "dark_red" => Some("§4".into()),
            "dark_purple" => Some("§5".into()),
            "gold" => Some("§6".into()),
            "gray" | "grey" => Some("§7".into()),
            "dark_gray" | "dark_grey" => Some("§8".into()),
            "blue" => Some("§9".into()),
            "green" => Some("§a".into()),
            "aqua" => Some("§b".into()),
            "red" => Some("§c".into()),
            "light_purple" => Some("§d".into()),
            "yellow" => Some("§e".into()),
            "white" => Some("§f".into()),
            hex if hex.starts_with('#') => hex_code(hex),
            _ => None,
        };
        match code {
            Some(code) => out.push_str(&code),
            None => out.push_str(&rest[start..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// DeluxeHub's `TextUtil.color`: `<center>` pads with spaces to the middle of a 60 wide line.
fn announcement_line(line: &str) -> TextComponent {
    if !line.contains("<center>") {
        return TextComponent::from_legacy_string(&mini_message(line));
    }
    let mut stripped = String::new();
    let mut in_tag = false;
    for c in line.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => stripped.push(c),
            _ => {}
        }
    }
    let spaces = CENTER_TOTAL_WIDTH.saturating_sub(stripped.chars().count()) / 2;
    TextComponent::text(&" ".repeat(spaces)).add_child(TextComponent::from_legacy_string(
        &mini_message(&line.replace("<center>", "")),
    ))
}

// ---------------------------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
struct StoredItem {
    id: String,
    count: u8,
    /// Data component patch: the component's WIT name and its network encoding.
    components: Vec<(String, Vec<u8>)>,
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredEffect {
    effect: String,
    duration: u32,
    amplifier: u8,
    ambient: bool,
    show_particles: bool,
    show_icon: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    world: String,
    /// Empty in snapshots written before it was stored.
    #[serde(default)]
    dimension: String,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    gamemode: String,
    health: f32,
    food: u8,
    saturation: f32,
    #[serde(default)]
    experience_level: i32,
    #[serde(default)]
    experience_progress: f32,
    #[serde(default)]
    experience_points: i32,
    #[serde(default)]
    effects: Vec<StoredEffect>,
    main: Vec<Option<StoredItem>>,
    helmet: Option<StoredItem>,
    chestplate: Option<StoredItem>,
    leggings: Option<StoredItem>,
    boots: Option<StoredItem>,
    off_hand: Option<StoredItem>,
    /// The ender chest, only when it has to be put back: after switching between survival
    /// worlds or a visit to the test world.
    #[serde(default)]
    ender: Option<Vec<Option<StoredItem>>>,
}

const ENDER_SLOTS: u8 = 27;

async fn read_ender_chest(player: &Player) -> Result<Vec<Option<StoredItem>>, String> {
    let mut items = Vec::with_capacity(usize::from(ENDER_SLOTS));
    for slot in 0..ENDER_SLOTS {
        items.push(store_checked(player.get_ender_chest_item(slot)).await?);
    }
    Ok(items)
}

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

/// The item's namespaced id; `get_registry_key` leaves out the `minecraft:` namespace.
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
        id: stack.get_registry_key().await,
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

/// Stores a slot and checks that the stored copy builds the same item again.
async fn store_checked(stack: Option<ItemStack>) -> Result<Option<StoredItem>, String> {
    let Some(stack) = stack else {
        return Ok(None);
    };
    if item_id(&stack).await == "minecraft:air" || stack.get_count().await == 0 {
        return Ok(None);
    }
    let Some(stored) = store_item(&stack).await else {
        return Err(format!(
            "{} has a component without a name",
            stack.get_registry_key().await
        ));
    };
    let copy = restore_item(&stored).await;
    let same = copy.get_registry_key().await == stored.id
        && copy.get_count().await == stored.count
        && copy.get_components().await.len() == stored.components.len();
    if !same {
        return Err(format!("{} does not survive a round trip", stored.id));
    }
    Ok(Some(stored))
}

fn store_effect(effect: &StatusEffectInstance) -> Result<StoredEffect, String> {
    let name = effects::ALL
        .iter()
        .find(|(_, other)| *other == effect.effect_type)
        .map(|(name, _)| *name)
        .ok_or_else(|| "an effect without a name".to_string())?;
    Ok(StoredEffect {
        effect: name.into(),
        duration: effect.duration,
        amplifier: effect.amplifier,
        ambient: effect.ambient,
        show_particles: effect.show_particles,
        show_icon: effect.show_icon,
    })
}

fn restore_effect(effect: &StoredEffect) -> Option<StatusEffectInstance> {
    let effect_type = effects::ALL
        .iter()
        .find(|(name, _)| *name == effect.effect)
        .map(|(_, effect_type)| *effect_type)?;
    Some(StatusEffectInstance {
        effect_type,
        duration: effect.duration,
        amplifier: effect.amplifier,
        ambient: effect.ambient,
        show_particles: effect.show_particles,
        show_icon: effect.show_icon,
    })
}

fn gamemode_name(mode: GameMode) -> &'static str {
    match mode {
        GameMode::Survival => "survival",
        GameMode::Creative => "creative",
        GameMode::Adventure => "adventure",
        GameMode::Spectator => "spectator",
    }
}

fn gamemode_from(name: &str) -> GameMode {
    match name {
        "creative" => GameMode::Creative,
        "adventure" => GameMode::Adventure,
        "spectator" => GameMode::Spectator,
        _ => GameMode::Survival,
    }
}

/// The game mode to come back to survival with. Creative and spectator stay behind, so neither
/// the test world nor an old snapshot can bring them into a survival world.
fn survival_gamemode(name: &str) -> GameMode {
    match gamemode_from(name) {
        GameMode::Adventure => GameMode::Adventure,
        _ => GameMode::Survival,
    }
}

async fn take_snapshot(player: &Player) -> Result<Snapshot, String> {
    let inventory = player.get_inventory();
    let mut main = Vec::with_capacity(MAIN_SLOTS as usize);
    for slot in 0..MAIN_SLOTS {
        main.push(store_checked(player.get_inventory_item(slot)).await?);
    }
    let effects = player
        .get_active_effects()
        .iter()
        .map(store_effect)
        .collect::<Result<Vec<_>, _>>()?;
    let (x, y, z) = player.get_position();
    Ok(Snapshot {
        world: player.get_world().get_name(),
        dimension: player.get_world().get_dimension(),
        x,
        y,
        z,
        yaw: player.get_yaw(),
        pitch: player.get_pitch(),
        gamemode: gamemode_name(player.get_gamemode()).into(),
        health: player.get_health(),
        food: player.get_food_level(),
        saturation: player.get_saturation(),
        experience_level: player.get_experience_level(),
        experience_progress: player.get_experience_progress(),
        experience_points: player.get_experience_points(),
        effects,
        main,
        helmet: store_checked(inventory.get_helmet()).await?,
        chestplate: store_checked(inventory.get_chestplate()).await?,
        leggings: store_checked(inventory.get_leggings()).await?,
        boots: store_checked(inventory.get_boots()).await?,
        off_hand: store_checked(inventory.get_off_hand()).await?,
        ender: None,
    })
}

async fn apply_snapshot_items(player: &Player, snapshot: &Snapshot) {
    let inventory = player.get_inventory();
    inventory.clear_all().await;
    for (slot, item) in snapshot.main.iter().enumerate() {
        if let (Ok(slot), Some(item)) = (u8::try_from(slot), item) {
            player
                .set_inventory_item(slot, Some(restore_item(item).await))
                .await;
        }
    }
    inventory
        .set_helmet(restore_slot(&snapshot.helmet).await)
        .await;
    inventory
        .set_chestplate(restore_slot(&snapshot.chestplate).await)
        .await;
    inventory
        .set_leggings(restore_slot(&snapshot.leggings).await)
        .await;
    inventory
        .set_boots(restore_slot(&snapshot.boots).await)
        .await;
    inventory
        .set_off_hand(restore_slot(&snapshot.off_hand).await)
        .await;
    if let Some(ender) = &snapshot.ender {
        player.clear_ender_chest().await;
        for (slot, item) in ender.iter().enumerate() {
            if let (Ok(slot), Some(item)) = (u8::try_from(slot), item) {
                player
                    .set_ender_chest_item(slot, Some(restore_item(item).await))
                    .await;
            }
        }
    }
}

/// The old lobby portal's `experienceForLevel`: total experience at the start of a level.
fn experience_for_level(level: i32) -> i32 {
    let level_f = f64::from(level);
    if level <= 16 {
        level * level + 6 * level
    } else if level <= 31 {
        (2.5 * level_f * level_f - 40.5 * level_f + 360.0) as i32
    } else {
        (4.5 * level_f * level_f - 162.5 * level_f + 2220.0) as i32
    }
}

// ---------------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------------

struct Countdown {
    label: String,
    started_tick: u64,
    last_second: u64,
    start: Position,
}

#[derive(Default)]
struct HubPlayer {
    /// Set when the player was last moved into the hub.
    entered_tick: u64,
    hide_players: bool,
    jump_ready_tick: u64,
    hider_ready_tick: u64,
    item_used_tick: u64,
    launch_ready_tick: u64,
    sidebar_from_tick: u64,
    sidebar_lines: Vec<String>,
    pvp_message_tick: u64,
    pickup_message_tick: u64,
    last_block_y: Option<i32>,
    /// What the hub last set `allow_flight` to; the API has no getter.
    flight_allowed: bool,
}

#[derive(Clone, Copy)]
struct Npc {
    entity_id: i32,
    eye: Position,
    head: Option<(u8, u8)>,
}

#[derive(Default)]
struct State {
    tick: u64,
    /// Online players on the hub, by uuid. A snapshot file is the persistent mark.
    hub: HashMap<String, HubPlayer>,
    countdowns: HashMap<String, Countdown>,
    combat: HashMap<String, u64>,
    open_menus: HashSet<String>,
    /// Players whose hub state is being set up; the world check waits for them.
    joining: HashSet<String>,
    /// Tick each player last left the hub, so the teleport out can finish first.
    left: HashMap<String, u64>,
    portal_ready: HashMap<String, u64>,
    announcement: usize,
    /// Ticks the main globe has been loaded since the start.
    globe_loaded_ticks: u64,
    npcs_spawned: bool,
    npcs: Vec<Npc>,
    /// SimpleReconnect: the server each player was last on.
    last_server: HashMap<String, String>,
    /// Players the lobby server has seen, for DeluxeHub's first-join firework.
    hub_seen: HashSet<String>,
    /// Players who died and have not respawned yet.
    dead: HashSet<String>,
}

struct Shared {
    data_dir: PathBuf,
    config: Mutex<Arc<Config>>,
    state: Mutex<State>,
    /// Whether a snapshot file exists, for the players it was asked about.
    snapshots: Mutex<HashMap<String, bool>>,
}

impl Shared {
    fn config(&self) -> Arc<Config> {
        Arc::clone(
            &self
                .config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn snapshots(&self) -> MutexGuard<'_, HashMap<String, bool>> {
        self.snapshots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn snapshot_path(&self, id: &str) -> PathBuf {
        self.data_dir.join("snapshots").join(format!("{id}.json"))
    }

    fn read_snapshot(&self, id: &str) -> Option<Snapshot> {
        let path = self.snapshot_path(id);
        let contents = fs::read_to_string(&path).ok()?;
        match serde_json::from_str(&contents) {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                error!(path = %path.display(), %error, "Unreadable hub inventory snapshot");
                None
            }
        }
    }

    /// Every tick asks this for every player, so the disk only answers the first time.
    fn has_snapshot(&self, id: &str) -> bool {
        let mut snapshots = self.snapshots();
        if let Some(exists) = snapshots.get(id) {
            return *exists;
        }
        let exists = self.snapshot_path(id).exists();
        snapshots.insert(id.to_string(), exists);
        exists
    }

    fn write_snapshot(&self, id: &str, snapshot: &Snapshot) -> Result<(), String> {
        // Looked up again afterwards, whether or not the write worked.
        self.snapshots().remove(id);
        let path = self.snapshot_path(id);
        let contents = serde_json::to_string(snapshot).map_err(|error| error.to_string())?;
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, &contents).map_err(|error| error.to_string())?;
        fs::rename(&temporary, &path).map_err(|error| error.to_string())?;
        // Read it back: the inventory is only cleared once this file is known to be good.
        let check = fs::read_to_string(&path).map_err(|error| error.to_string())?;
        serde_json::from_str::<Snapshot>(&check).map_err(|error| error.to_string())?;
        Ok(())
    }

    fn retire_snapshot(&self, id: &str) {
        let path = self.snapshot_path(id);
        let last = path.with_extension("last.json");
        self.snapshots().remove(id);
        if let Err(error) = fs::rename(&path, &last) {
            warn!(path = %path.display(), %error, "Could not retire a hub inventory snapshot");
        }
    }

    fn save_json<T: Serialize>(&self, name: &str, value: &T) {
        let path = self.data_dir.join(name);
        match serde_json::to_string_pretty(value) {
            Ok(contents) => {
                let temporary = path.with_extension("tmp");
                if let Err(error) =
                    fs::write(&temporary, contents).and_then(|()| fs::rename(&temporary, &path))
                {
                    warn!(path = %path.display(), %error, "Could not save hub data");
                }
            }
            Err(error) => warn!(path = %path.display(), %error, "Could not encode hub data"),
        }
    }

    fn set_last_server(&self, id: &str, server: &str) {
        let last_server = {
            let mut state = self.state();
            if state.last_server.get(id).map(String::as_str) == Some(server) {
                return;
            }
            state.last_server.insert(id.to_string(), server.to_string());
            state.last_server.clone()
        };
        self.save_json("last_server.json", &last_server);
    }

    /// Marks the player as seen by the lobby; true the first time.
    fn first_hub_join(&self, id: &str) -> bool {
        let seen = {
            let mut state = self.state();
            if !state.hub_seen.insert(id.to_string()) {
                return false;
            }
            let mut seen: Vec<String> = state.hub_seen.iter().cloned().collect();
            seen.sort();
            seen
        };
        self.save_json("hub_seen.json", &seen);
        true
    }
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(data_dir: &Path, name: &str) -> T {
    let path = data_dir.join(name);
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents).unwrap_or_else(|error| {
            warn!(path = %path.display(), %error, "Unreadable hub data");
            T::default()
        }),
        Err(_) => T::default(),
    }
}

async fn hub_world(server: &Server, config: &Config) -> World {
    extra_overworld(server, &config.world).await
}

fn dimension_from(name: &str) -> Dimension {
    match name {
        "minecraft:the_nether" => Dimension::Nether,
        "minecraft:the_end" => Dimension::End,
        _ => Dimension::Overworld,
    }
}

/// The loaded world with this name and dimension.
fn loaded_world(server: &Server, name: &str, dimension: &str) -> Option<World> {
    server.get_all_worlds().into_iter().find(|world| {
        world.get_name() == name && (dimension.is_empty() || world.get_dimension() == dimension)
    })
}

/// The extra world that `world` belongs to, or [`MAIN_GROUP`].
fn survival_group(config: &Config, world: &str) -> String {
    config
        .extra_worlds
        .iter()
        .find(|extra| world_in_group(world, &extra.world))
        .map_or_else(|| MAIN_GROUP.to_string(), |extra| extra.world.clone())
}

/// A player who has never been in an extra world: nothing in their pockets, at its spawn.
fn fresh_state(extra: &ExtraWorld) -> Snapshot {
    Snapshot {
        world: extra.world.clone(),
        dimension: "minecraft:overworld".into(),
        x: extra.spawn.x,
        y: extra.spawn.y,
        z: extra.spawn.z,
        yaw: extra.spawn.yaw,
        pitch: extra.spawn.pitch,
        gamemode: "survival".into(),
        health: 20.0,
        food: 20,
        saturation: 5.0,
        experience_level: 0,
        experience_progress: 0.0,
        experience_points: 0,
        effects: Vec::new(),
        main: Vec::new(),
        helmet: None,
        chestplate: None,
        leggings: None,
        boots: None,
        off_hand: None,
        ender: Some(Vec::new()),
    }
}

/// Every survival world has its own inventory, ender chest, health, experience and place.
/// `pending` is what the player had when they came to the hub. Going to another world, it is
/// stored under the world it came from and replaced by what they had in `target`.
async fn switch_world(
    shared: &Shared,
    config: &Config,
    player: &Player,
    id: &str,
    pending: Snapshot,
    target: Option<&str>,
) -> Result<Snapshot, String> {
    let from = survival_group(config, &pending.world);
    let Some(to) = target.filter(|to| *to != from) else {
        return Ok(pending);
    };
    let folder = shared.data_dir.join("worlds").join(id);
    let file = |group: &str| {
        folder.join(if group == MAIN_GROUP {
            "main.json".to_string()
        } else {
            format!("{group}.json")
        })
    };
    let next = match fs::read_to_string(file(to)) {
        Ok(contents) => serde_json::from_str::<Snapshot>(&contents)
            .map_err(|error| format!("unreadable state of {to:?}: {error}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => config
            .extra_worlds
            .iter()
            .find(|extra| extra.world == to)
            .map(fresh_state)
            .ok_or_else(|| "nothing stored for the main world".to_string())?,
        Err(error) => return Err(error.to_string()),
    };

    let mut stored = pending;
    if stored.ender.is_none() {
        stored.ender = Some(read_ender_chest(player).await?);
    }
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let contents = serde_json::to_string(&stored).map_err(|error| error.to_string())?;
    let temporary = file(&from).with_extension("tmp");
    fs::write(&temporary, contents)
        .and_then(|()| fs::rename(&temporary, file(&from)))
        .map_err(|error| error.to_string())?;
    shared.write_snapshot(id, &next)?;
    Ok(next)
}

/// Whether a world is `base` or its own nether or end, which the server makes as `<base>_nether`
/// and `<base>_the_end`: a portal in the lobby or the test world stays inside that world.
fn world_in_group(name: &str, base: &str) -> bool {
    name == base
        || name
            .strip_prefix(base)
            .is_some_and(|rest| rest == "_nether" || rest == "_the_end")
}

fn in_hub_world(player: &Player, config: &Config) -> bool {
    world_in_group(&player.get_world().get_name(), &config.world)
}

fn in_test_world(player: &Player, config: &Config) -> bool {
    config.test_world.enabled
        && world_in_group(&player.get_world().get_name(), &config.test_world.world)
}

fn can_use_test_world(config: &Config, _player: &Player) -> bool {
    config.test_world.enabled
}

fn in_test_group(config: &Config, world: &str) -> bool {
    config.test_world.enabled && world_in_group(world, &config.test_world.world)
}

/// Empties the player, with the ender chest saved next to the rest of the snapshot, and gives
/// them creative. Nothing happens without a snapshot to come back to.
async fn settle_in_test_world(shared: &Shared, player: &Player) -> Result<(), String> {
    let id = player.get_id().to_string();
    let mut snapshot = shared.read_snapshot(&id).ok_or("no survival snapshot")?;
    if snapshot.ender.is_none() {
        snapshot.ender = Some(read_ender_chest(player).await?);
        shared.write_snapshot(&id, &snapshot)?;
        player.clear_ender_chest().await;
    }
    player.clear_effects();
    player.get_inventory().clear_all().await;
    set_flight(shared, player, false);
    player.set_gamemode(GameMode::Creative).await;
    // A player who is in creative already is not changed by the line above, and then the flight
    // that was just switched off would stay off.
    set_flight(shared, player, true);
    Ok(())
}

/// Marks a player who is in the test world as being on the lobby side.
fn track_in_test_world(shared: &Shared, config: &Config, id: &str) {
    let mut state = shared.state();
    let tick = state.tick;
    let entry = state.hub.entry(id.to_string()).or_default();
    entry.entered_tick = tick;
    entry.sidebar_from_tick = tick + config.sidebar.join_delay_ticks;
    entry.sidebar_lines.clear();
}

/// Someone is in the test world without this plugin having sent them there. Their survival
/// state is stored with the world spawn as the place to come back to.
async fn adopt_in_test_world(shared: &Shared, config: &Config, server: &Server, player: &Player) {
    let id = player.get_id().to_string();
    if !shared.has_snapshot(&id) {
        let saved = take_snapshot(player).await.and_then(|mut snapshot| {
            let world = server
                .get_world_by_name(&config.survival_world)
                .ok_or("no survival world")?;
            let spawn = world.get_spawn_location().pos;
            snapshot.world = world.get_name();
            snapshot.dimension = world.get_dimension();
            snapshot.x = f64::from(spawn.x) + 0.5;
            snapshot.y = f64::from(world.get_motion_blocking_height(spawn.x, spawn.z)) + 1.0;
            snapshot.z = f64::from(spawn.z) + 0.5;
            shared.write_snapshot(&id, &snapshot)
        });
        if let Err(reason) = saved {
            error!(player = %player.get_name(), %reason, "Could not save the survival state in the test world");
            player.set_gamemode(GameMode::Survival).await;
            return;
        }
    }
    track_in_test_world(shared, config, &id);
    if let Err(reason) = settle_in_test_world(shared, player).await {
        error!(player = %player.get_name(), %reason, "Could not set up a player in the test world");
    }
}

/// Whether a player may be in creative or spectator in a survival world: staff who can change
/// their own game mode there.
async fn may_leave_survival_mode(player: &Player) -> bool {
    is_op(player) || player.has_permission("minecraft:command.gamemode".to_string()).await
}

/// From the lobby to the test world. The survival snapshot stays stored, so the
/// player counts as on the lobby side and `/hub` or the selector bring them back.
async fn enter_test_world(shared: &Shared, server: &Server, player: &Player) {
    let config = shared.config();
    if !shared.has_snapshot(&player.get_id().to_string()) {
        return;
    }
    let world = server
        .get_all_worlds()
        .into_iter()
        .find(|world| world.get_name() == config.test_world.world);
    let world = match world {
        Some(world) => world,
        None => extra_overworld(server, &config.test_world.world).await,
    };
    {
        let mut state = shared.state();
        let tick = state.tick;
        if let Some(entry) = state.hub.get_mut(&player.get_id().to_string()) {
            entry.entered_tick = tick;
        }
    }
    if let Err(reason) = settle_in_test_world(shared, player).await {
        error!(%reason, "Could not save the ender chest; not entering the test world");
        return;
    }
    let spawn = &config.test_world.spawn;
    player.teleport(spot_position(spawn), Some(spawn.yaw), Some(spawn.pitch), world).await;
    refresh_visibility(shared, server);
}

async fn restore_slot(item: &Option<StoredItem>) -> Option<ItemStack> {
    match item {
        Some(item) => Some(restore_item(item).await),
        None => None,
    }
}

async fn extra_overworld(server: &Server, name: &str) -> World {
    let loaded = server
        .get_all_worlds()
        .into_iter()
        .find(|world| world.get_name() == name);
    match loaded {
        Some(world) => world,
        None => {
            server
                .create_world(name.to_string(), Dimension::Overworld)
                .await
        }
    }
}

fn spot_position(spot: &Spot) -> Position {
    (spot.x, spot.y, spot.z)
}

/// The sandbox: the test world, with its own nether and end. Everyone has operator commands
/// there and nowhere else. The hub stays protected for everyone but real operators.
static SANDBOX_WORLDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn set_sandbox_worlds(config: &Config) {
    let mut worlds = Vec::new();
    if config.test_world.enabled {
        worlds.push(config.test_world.world.clone());
    }
    *SANDBOX_WORLDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = worlds;
}

fn in_sandbox_world(name: &str) -> bool {
    SANDBOX_WORLDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|base| world_in_group(name, base))
}

/// Whether the player is free of the hub and survival rules: a real operator, or anyone in the
/// sandbox.
fn is_op(player: &Player) -> bool {
    !matches!(player.get_permission_level(), PermissionLevel::Zero)
        || in_sandbox_world(&player.get_world().get_name())
}

/// Whether the player may build here: sandbox rights and creative.
fn can_build(player: &Player) -> bool {
    is_op(player) && player.get_gamemode() == GameMode::Creative
}

fn player_by_entity_id(server: &Server, entity_id: i32) -> Option<Player> {
    server
        .get_all_players()
        .into_iter()
        .find(|player| player.as_entity().get_id() as i32 == entity_id)
}

/// Players on the lobby (`true`) or on survival (`false`), apart from `except`.
fn players_on(shared: &Shared, server: &Server, hub: bool, except: Option<&str>) -> Vec<Player> {
    server
        .get_all_players()
        .into_iter()
        .filter(|player| {
            let id = player.get_id().to_string();
            Some(id.as_str()) != except && shared.has_snapshot(&id) == hub
        })
        .collect()
}

fn send_to(players: &[Player], message: &TextComponent) {
    let json = message.to_json();
    for player in players {
        match TextComponent::from_json(&json) {
            Ok(message) => player.send_system_message(message, false),
            Err(error) => warn!(%error, "Could not copy a hub message"),
        }
    }
}

fn vanilla_join_message(name: &str) -> TextComponent {
    TextComponent::translate("multiplayer.player.joined", vec![TextComponent::text(name)])
        .color_named(NamedColor::Yellow)
}

fn vanilla_left_message(name: &str) -> TextComponent {
    TextComponent::translate("multiplayer.player.left", vec![TextComponent::text(name)])
        .color_named(NamedColor::Yellow)
}

// ---------------------------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------------------------

struct HubPlugin;

impl Plugin for HubPlugin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: PLUGIN_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "The lobby, sandbox worlds and world switching".into(),
            dependencies: vec![],
            permissions: vec![
                pumpkin_plugin_api::permissions::FS_READ_DATA.into(),
                pumpkin_plugin_api::permissions::FS_WRITE_DATA.into(),
            ],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let data_dir = PathBuf::from(context.get_data_folder());
        if let Err(error) = fs::create_dir_all(data_dir.join("snapshots")) {
            warn!(path = %data_dir.display(), %error, "Could not create the hub data folder");
        }
        let config = load_config(&data_dir);
        set_sandbox_worlds(&config);
        let state = State {
            last_server: read_json(&data_dir, "last_server.json"),
            hub_seen: read_json::<Vec<String>>(&data_dir, "hub_seen.json")
                .into_iter()
                .collect(),
            ..State::default()
        };
        let shared = Arc::new(Shared {
            data_dir,
            config: Mutex::new(Arc::new(config.clone())),
            snapshots: Mutex::new(HashMap::new()),
            state: Mutex::new(state),
        });

        let world = hub_world(&context.get_server(), &config).await;
        info!(world = %world.get_name(), "Hub world ready");

        let commands = [
            ("hub", "Return to the Hub", Destination::Hub),
            ("lobby", "Return to the Hub", Destination::Hub),
            ("survival", "Connect to Survival", Destination::Survival),
        ];
        for (label, description, destination) in commands {
            let node = format!("command.{label}");
            register_permission(&context, &node, description);
            let command = Command::new(&[label.to_string()], description).execute(HubCommand {
                shared: Arc::clone(&shared),
                label,
                destination,
            });
            context.register_command(command, format!("{PLUGIN_NAME}:{node}")).await;
        }

        macro_rules! handler {
            ($handler:expr, $priority:expr, $blocking:expr) => {
                context.register_event_handler($handler, $priority, $blocking);
            };
        }
        handler!(TickHandler(Arc::clone(&shared)), EventPriority::Normal, false);
        handler!(JoinHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(LeaveHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(DamageHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(PvpHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(FoodHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(DropHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(TrampleHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(PickupHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(SwapHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(ClickHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(CloseHandler(Arc::clone(&shared)), EventPriority::Normal, false);
        handler!(InteractHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(EntityInteractHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(BreakHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(PlaceHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(CommandHandlerEvent(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(ChatHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(FlightHandler(Arc::clone(&shared)), EventPriority::Normal, true);
        handler!(DeathHandler(Arc::clone(&shared)), EventPriority::Lowest, false);
        handler!(RespawnWorldHandler(Arc::clone(&shared)), EventPriority::Highest, true);
        handler!(RespawnHandler(Arc::clone(&shared)), EventPriority::Lowest, false);
        handler!(PermissionHandler, EventPriority::Highest, true);

        info!("Hub loaded");
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        Ok(())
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

// ---------------------------------------------------------------------------------------------
// Proxy commands
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Hub,
    Survival,
}

struct HubCommand {
    shared: Arc<Shared>,
    label: &'static str,
    destination: Destination,
}

impl CommandHandler for HubCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        let label = self.label;
        let player = sender.as_player();
        match self.destination {
            Destination::Hub => match player {
                Some(player) => begin_countdown(&self.shared, &player, label),
                None => sender.send_message(TextComponent::text(&format!(
                    "Alleen spelers kunnen /{label} gebruiken."
                ))),
            },
            Destination::Survival => match player {
                Some(player) if self.shared.has_snapshot(&player.get_id().to_string()) => {
                    connect_to_survival(&self.shared, &server, &player, None).await;
                }
                // From an extra world the main one is still another server: store what the
                // player has here and load their main survival state.
                Some(player)
                    if survival_group(
                        &self.shared.config(),
                        &player.get_world().get_name(),
                    ) != MAIN_GROUP =>
                {
                    let id = player.get_id().to_string();
                    match take_snapshot(&player).await.and_then(|snapshot| self.shared.write_snapshot(&id, &snapshot)) {
                        Ok(()) => connect_to_survival(&self.shared, &server, &player, Some(MAIN_GROUP)).await,
                        Err(reason) => error!(%reason, "Could not save the state for /survival"),
                    }
                }
                // Velocity's `/server` answer when already there.
                Some(player) => player.send_system_message(
                    TextComponent::text("You are already connected to this server!")
                        .color_named(NamedColor::Red),
                    false,
                ),
                None => sender.send_message(TextComponent::text(&format!(
                    "Alleen spelers kunnen /{label} gebruiken."
                ))),
            },
        }
        Ok(1)
    }
}

fn combat_seconds_left(state: &State, id: &str) -> u64 {
    state
        .combat
        .get(id)
        .map_or(0, |&end| end.saturating_sub(state.tick).div_ceil(20))
}

fn begin_countdown(shared: &Shared, player: &Player, label: &str) {
    let id = player.get_id().to_string();
    let combat = combat_seconds_left(&shared.state(), &id);
    if combat > 0 {
        player.send_system_message(
            colored(
                &format!("You are in combat. You can teleport in {combat}s."),
                ERROR_RED,
            ),
            false,
        );
        return;
    }
    // The test world keeps the hub snapshot, but from there /hub still goes back to the lobby.
    if shared.has_snapshot(&id) && in_hub_world(player, &shared.config()) {
        player.send_system_message(
            TextComponent::text(&format!("You are already in the {label}.")),
            false,
        );
        return;
    }
    {
        let mut state = shared.state();
        if state.countdowns.contains_key(&id) {
            return;
        }
        let tick = state.tick;
        state.countdowns.insert(
            id,
            Countdown {
                label: label.to_string(),
                started_tick: tick,
                last_second: COUNTDOWN_SECONDS,
                start: player.get_position(),
            },
        );
    }
    info!("Starting /{label} countdown for {}", player.get_name());
    play_countdown_tick(player, COUNTDOWN_SECONDS, label);
}

fn play_countdown_tick(player: &Player, seconds: u64, label: &str) {
    // The survival server's answer to the proxy's particle message.
    let (x, y, z) = player.get_position();
    player
        .get_world()
        .spawn_particle(Particle::Portal, (x, y + 1.0, z), (0.38, 0.8, 0.38), 0.08, 28);
    player.play_sound(Sound::UiButtonClick, SoundCategory::Master, 0.7, 1.0);
    let unit = if seconds == 1 { "second" } else { "seconds" };
    player.show_actionbar(
        colored(&format!("Teleporting to {label} in "), DEFAULT_WHITE)
            .add_child(colored(&seconds.to_string(), DEFAULT_PINK))
            .add_child(colored(&format!(" {unit}"), DEFAULT_WHITE)),
    );
}

fn cancel_countdown(shared: &Shared, player: &Player, moved: bool) {
    if shared
        .state()
        .countdowns
        .remove(&player.get_id().to_string())
        .is_none()
    {
        return;
    }
    player.show_actionbar(TextComponent::text(""));
    if moved {
        player.play_sound(Sound::EntityVillagerNo, SoundCategory::Master, 0.8, 1.0);
        player.send_system_message(colored("Teleport cancelled because you moved.", ERROR_RED), false);
    }
}

enum CountdownStep {
    Tick(u64, String),
    Moved,
    Connect,
}

async fn tick_countdowns(shared: &Shared, config: &Config, server: &Server) {
    let ids: Vec<String> = shared.state().countdowns.keys().cloned().collect();
    for id in ids {
        let player = server
            .get_all_players()
            .into_iter()
            .find(|player| player.get_id().to_string() == id);
        let Some(player) = player else {
            shared.state().countdowns.remove(&id);
            continue;
        };
        let position = player.get_position();
        let step = {
            let mut state = shared.state();
            let tick = state.tick;
            let Some(countdown) = state.countdowns.get_mut(&id) else {
                continue;
            };
            let (dx, dy, dz) = (
                position.0 - countdown.start.0,
                position.1 - countdown.start.1,
                position.2 - countdown.start.2,
            );
            let elapsed = tick.saturating_sub(countdown.started_tick);
            if dx * dx + dy * dy + dz * dz > MOVE_CANCEL_DISTANCE_SQ {
                CountdownStep::Moved
            } else if elapsed >= COUNTDOWN_SECONDS * 20 {
                state.countdowns.remove(&id);
                CountdownStep::Connect
            } else {
                let left = (COUNTDOWN_SECONDS * 20 - elapsed).div_ceil(20);
                if left < countdown.last_second {
                    countdown.last_second = left;
                    CountdownStep::Tick(left, countdown.label.clone())
                } else {
                    continue;
                }
            }
        };
        match step {
            CountdownStep::Tick(seconds, label) => play_countdown_tick(&player, seconds, &label),
            CountdownStep::Moved => {
                info!("Cancelling /hub countdown for {} after movement.", player.get_name());
                cancel_countdown(shared, &player, true);
            }
            CountdownStep::Connect => {
                player.show_actionbar(TextComponent::text(""));
                if enter_hub(shared, config, server, &player, HubEntry::Switch).await {
                    player.play_sound(
                        Sound::EntityEndermanTeleport,
                        SoundCategory::Master,
                        1.0,
                        1.1,
                    );
                }
            }
        }
    }
}

/// Combat as the survival server reported it to the proxy: both sides of a hit, for 10 seconds.
fn mark_combat(shared: &Shared, player: &Player) {
    let id = player.get_id().to_string();
    let had_countdown = {
        let mut state = shared.state();
        let end = state.tick + COMBAT_SECONDS * 20;
        state.combat.insert(id.clone(), end);
        state.countdowns.remove(&id).is_some()
    };
    if had_countdown {
        player.show_actionbar(TextComponent::text(""));
        player.send_system_message(
            colored(
                &format!("Teleport cancelled: you are in combat for {COMBAT_SECONDS} seconds."),
                ERROR_RED,
            ),
            false,
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Switching servers
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum HubEntry {
    /// First connection to the network.
    Join,
    /// From survival.
    Switch,
}

/// Moves a player onto the lobby. False when the survival state could not be saved.
async fn enter_hub(shared: &Shared, config: &Config, server: &Server, player: &Player, entry: HubEntry) -> bool {
    let id = player.get_id().to_string();
    let name = player.get_name();
    if !shared.has_snapshot(&id) {
        let saved = take_snapshot(player).await.and_then(|snapshot| shared.write_snapshot(&id, &snapshot));
        if let Err(reason) = saved {
            // Nothing is touched, so the player keeps their survival state where they are.
            error!(player = %name, %reason, "Could not save the survival state for the hub");
            return false;
        }
        if entry == HubEntry::Switch {
            // The survival server sees a disconnect, the proxy a server switch.
            let survival = players_on(shared, server, false, Some(&id));
            send_to(&survival, &vanilla_left_message(&name));
            send_to(
                &survival,
                &TextComponent::text(&format!("{name} left the survival"))
                    .color_named(NamedColor::Gray),
            );
        }
    }
    {
        let mut state = shared.state();
        let tick = state.tick;
        let entry_state = state.hub.entry(id.clone()).or_default();
        entry_state.entered_tick = tick;
        entry_state.sidebar_from_tick = tick + config.sidebar.join_delay_ticks;
        entry_state.sidebar_lines.clear();
        entry_state.hide_players = false;
        state.countdowns.remove(&id);
    }
    shared.set_last_server(&id, LAST_SERVER_LOBBY);

    // Paper's join message.
    send_to(
        &players_on(shared, server, true, None),
        &TextComponent::text(&format!("{name} joined the hub")).color_named(NamedColor::Green),
    );
    if entry == HubEntry::Join {
        let mut survival: Vec<String> = players_on(shared, server, false, Some(&id))
            .iter()
            .map(Player::get_name)
            .collect();
        survival.sort_by_key(|name| name.to_lowercase());
        if !survival.is_empty() {
            player.send_system_message(
                TextComponent::text(&format!("Currently in survival: {}", survival.join(", ")))
                    .color_named(NamedColor::Gray),
                false,
            );
        }
    }

    player.clear_effects();
    player.set_gamemode(GameMode::Adventure).await;
    player.set_flying(false);
    set_flight(shared, player, config.double_jump.enabled && !is_op(player));
    give_hub_items(config, player, false).await;
    // DeluxeHub `join_settings`: heal and extinguish.
    player.set_food_level(20).await;
    player.set_health(player.get_max_health());
    player.as_entity().set_fire_ticks(0);
    player.teleport(
        spot_position(&config.spawn),
        Some(config.spawn.yaw),
        Some(config.spawn.pitch),
        hub_world(server, config).await,
    ).await;
    update_experience(shared, server).await;
    refresh_visibility(shared, server);

    let uuid = player.get_id();
    // Particles one tick after the spawn teleport, for the player alone.
    schedule_delayed_task(1, move |server| async move {
        if let Some(player) = server.get_player_by_uuid(uuid) {
            let (x, y, z) = player.get_position();
            let at = (x, y + SPAWN_PARTICLE_Y, z);
            player.spawn_particles(Particle::Portal, at, 55, (0.45, 0.8, 0.45), 0.15);
            player.spawn_particles(Particle::Poof, at, 24, (0.35, 0.5, 0.35), 0.04);
        }
    });
    let first_join = shared.first_hub_join(&id);
    let shared_config = config.clone();
    schedule_delayed_task(JOIN_ACTION_DELAY_TICKS, move |server| async move {
        if let Some(player) = server.get_player_by_uuid(uuid) {
            run_join_actions(&shared_config, &server, &player, first_join).await;
        }
    });
    true
}

/// DeluxeHub `join_events`, then the first-join firework.
async fn run_join_actions(config: &Config, server: &Server, player: &Player, first_join: bool) {
    let name = player.get_name();
    player.send_title_animation(20, 40, 20);
    player.show_subtitle(config.text(&config.subtitle.replace("{player}", &name)));
    player.show_title(config.text(&config.title.replace("{player}", &name)));
    player.play_sound(Sound::EntityEndermanTeleport, SoundCategory::Master, 1.0, 1.0);
    server.execute_command(
        format!("effect give {name} minecraft:resistance infinite 4 true"),
        ServerCommandSender::Console,
    ).await;
    if first_join {
        spawn_firework(server, player).await;
    }
}

/// DeluxeHub's firework: a large ball, power 1, with flicker and trail.
async fn spawn_firework(server: &Server, player: &Player) {
    // Bukkit's `setFireworkMeta`: 10 * (1 + power) + random(6) + random(7).
    let (x, y, z) = player.get_position();
    let seed = player
        .get_id()
        .to_string()
        .bytes()
        .fold(x.to_bits() ^ y.to_bits() ^ z.to_bits(), |hash, byte| {
            hash.wrapping_mul(31).wrapping_add(u64::from(byte))
        });
    let life_time = 20 + seed % 6 + (seed / 6) % 7;
    let colors = FIREWORK_COLORS
        .iter()
        .map(|color| color.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let command = format!(
        "execute at {name} run summon minecraft:firework_rocket ~ ~ ~ {{LifeTime:{life_time},\
         FireworksItem:{{id:\"minecraft:firework_rocket\",count:1,components:{{\
         \"minecraft:fireworks\":{{flight_duration:1b,explosions:[{{shape:\"large_ball\",\
         colors:[I;{colors}],has_trail:1b,has_twinkle:1b}}]}}}}}}}}",
        name = player.get_name(),
    );
    server.execute_command(command, ServerCommandSender::Console).await;
}

/// Sends a player from the lobby back to survival, where they were.
async fn connect_to_survival(shared: &Shared, server: &Server, player: &Player, target: Option<&str>) {
    let config = shared.config();
    let id = player.get_id().to_string();
    let Some(snapshot) = shared.read_snapshot(&id) else {
        return;
    };
    let name = player.get_name();
    let snapshot = match switch_world(shared, &config, player, &id, snapshot, target).await {
        Ok(snapshot) => snapshot,
        Err(reason) => {
            // Nothing has been changed; the player stays in the hub.
            error!(player = %name, %reason, "Could not switch survival worlds");
            player.send_system_message(
                TextComponent::text("Could not load that world's inventory, ask staff.")
                    .color_named(NamedColor::Red),
                false,
            );
            return;
        }
    };
    let entry = {
        let mut state = shared.state();
        let tick = state.tick;
        state.left.insert(id.clone(), tick);
        state.countdowns.remove(&id);
        state.hub.remove(&id)
    };
    clear_sidebar(player, entry.as_ref());

    let gamemode = survival_gamemode(&snapshot.gamemode);
    player.set_flying(false);
    player.set_allow_flight(false);
    player.set_gamemode(gamemode).await;
    player.clear_effects();
    apply_snapshot_items(player, &snapshot).await;
    let destination = &snapshot;
    let extra = survival_group(&config, &destination.world) != MAIN_GROUP;
    let mut world = loaded_world(server, &destination.world, &destination.dimension)
        .filter(|world| world.get_name() != config.world);
    if world.is_none() && extra {
        // After a restart an extra world is only loaded once somebody goes there.
        world = Some(
            server
                .create_world(
                    destination.world.clone(),
                    dimension_from(&destination.dimension),
                )
                .await,
        );
    }
    let world = world.or_else(|| server.get_world_by_name(&config.survival_world));
    match world {
        Some(world) => player.teleport(
            (destination.x, destination.y, destination.z),
            Some(destination.yaw),
            Some(destination.pitch),
            world,
        ).await,
        None => warn!(world = %snapshot.world, "Survival world of a hub snapshot is gone"),
    }
    restore_survival_stats(player, &snapshot).await;
    shared.retire_snapshot(&id);
    shared.set_last_server(&id, LAST_SERVER_SURVIVAL);

    let survival = players_on(shared, server, false, None);
    send_to(&survival, &vanilla_join_message(&name));
    send_to(
        &survival,
        &TextComponent::text(&format!("{name} joined the survival")).color_named(NamedColor::Green),
    );
    refresh_visibility(shared, server);
    update_experience(shared, server).await;
}

async fn restore_survival_stats(player: &Player, snapshot: &Snapshot) {
    player.set_health(snapshot.health.clamp(1.0, player.get_max_health()));
    player.set_food_level(snapshot.food.min(20)).await;
    player.set_saturation(snapshot.saturation.clamp(0.0, 20.0));
    player.set_experience_level(snapshot.experience_level).await;
    player.set_experience_progress(snapshot.experience_progress).await;
    player.set_experience_points(snapshot.experience_points).await;
    for effect in &snapshot.effects {
        match restore_effect(effect) {
            Some(effect) => player.add_effect(effect).await,
            None => warn!(effect = %effect.effect, "Unknown stored effect"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Hub items
// ---------------------------------------------------------------------------------------------

async fn item(item: &HubItem, config: &Config) -> ItemStack {
    let stack = ItemStack::new(&item.material, 1);
    stack.set_custom_name(Some(config.text(&item.name).italic(false))).await;
    stack.set_lore(
        item.lore
            .iter()
            .map(|line| config.text(line).italic(false))
            .collect(),
    ).await;
    stack
}

async fn give_hub_items(config: &Config, player: &Player, hidden: bool) {
    player.get_inventory().clear_all().await;
    let items = &config.items;
    let hider = if hidden {
        &items.hider_hidden
    } else {
        &items.hider_shown
    };
    for hub_item in [&items.info, &items.selector, hider] {
        player.set_inventory_item(hub_item.slot, Some(item(hub_item, config).await)).await;
    }
}

/// Whether the hub items are where they belong and nothing else is in the inventory.
async fn hub_items_intact(config: &Config, player: &Player, hidden: bool) -> bool {
    let items = &config.items;
    let hider = if hidden {
        &items.hider_hidden
    } else {
        &items.hider_shown
    };
    let expected: HashMap<u8, &str> = [&items.info, &items.selector, hider]
        .iter()
        .map(|hub_item| (hub_item.slot, hub_item.material.as_str()))
        .collect();
    let inventory = player.get_inventory();
    if let Some(stack) = inventory.get_off_hand()
        && stack.get_count().await > 0
    {
        return false;
    }
    for slot in 0..MAIN_SLOTS {
        let id = match player.get_inventory_item(slot) {
            Some(stack) if stack.get_count().await > 0 => Some(item_id(&stack).await),
            _ => None,
        }
        .filter(|id| id != "minecraft:air");
        let matches = match (expected.get(&slot), id) {
            (Some(material), Some(id)) => id == *material,
            (None, None) => true,
            _ => false,
        };
        if !matches {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------------------------
// Visibility, experience and the sidebar
// ---------------------------------------------------------------------------------------------

/// Each side only sees its own players, in the world and in the tab list, the way two servers
/// would. DeluxeHub's player hider hides the rest of the lobby on top of that.
fn refresh_visibility(shared: &Shared, server: &Server) {
    let players = server.get_all_players();
    let sides: Vec<(String, bool)> = players
        .iter()
        .map(|player| {
            let id = player.get_id().to_string();
            let hub = shared.has_snapshot(&id);
            (id, hub)
        })
        .collect();
    let hiders: HashSet<String> = {
        let state = shared.state();
        state
            .hub
            .iter()
            .filter(|(_, entry)| entry.hide_players)
            .map(|(id, _)| id.clone())
            .collect()
    };
    for (viewer, (viewer_id, viewer_hub)) in players.iter().zip(&sides) {
        for (other, (other_id, other_hub)) in server.get_all_players().into_iter().zip(&sides) {
            if other_id == viewer_id {
                continue;
            }
            let visible = viewer_hub == other_hub && !(*viewer_hub && hiders.contains(viewer_id));
            if visible {
                viewer.show_player(other);
            } else {
                viewer.hide_player(other);
            }
        }
    }
}

/// The experience bar shows how many players are on the lobby.
async fn update_experience(shared: &Shared, server: &Server) {
    let hub = players_on(shared, server, true, None);
    let level = i32::try_from(hub.len()).unwrap_or(i32::MAX);
    let total = experience_for_level(level);
    for player in hub {
        if player.get_experience_level() != level || player.get_experience_progress() != 0.0 {
            player.set_experience_level(level).await;
            player.set_experience_progress(0.0).await;
            player.set_experience_points(total).await;
        }
    }
}

fn update_sidebar(shared: &Shared, config: &Config, hub_count: usize, player: &Player) {
    if !config.sidebar.enabled {
        return;
    }
    let fill = |text: &str| {
        text.replace("{player}", &player.get_name())
            .replace("{online}", &hub_count.to_string())
            .replace("{max}", &config.hub_max_players.to_string())
    };
    // Scores show their holder's name, so every line is a unique holder: a trailing colour code
    // per line keeps equal lines apart without showing anything.
    let lines: Vec<String> = config
        .sidebar
        .lines
        .iter()
        .enumerate()
        .map(|(index, line)| format!("{}§{:x}§r", colorize(&fill(line)), index))
        .collect();
    let id = player.get_id().to_string();
    let old = {
        let mut state = shared.state();
        let Some(entry) = state.hub.get_mut(&id) else {
            return;
        };
        std::mem::replace(&mut entry.sidebar_lines, lines.clone())
    };
    let Some(java) = player.as_java() else {
        return;
    };
    let scoreboard = java.get_scoreboard();
    let title = config.text(&fill(&config.sidebar.title));
    if old.is_empty() {
        scoreboard.add_objective(SIDEBAR, title, RenderType::Integer, Some(NumberFormat::Blank));
        scoreboard.set_display_slot(DisplaySlot::Sidebar, SIDEBAR);
    } else {
        scoreboard.update_objective(SIDEBAR, title, RenderType::Integer, Some(NumberFormat::Blank));
    }
    for line in old.iter().filter(|line| !lines.contains(line)) {
        scoreboard.remove_score(line, SIDEBAR);
    }
    let count = lines.len() as i32;
    for (index, line) in lines.iter().enumerate() {
        if !old.contains(line) {
            scoreboard.update_score(line, SIDEBAR, count - index as i32, None);
        }
    }
}

fn clear_sidebar(player: &Player, entry: Option<&HubPlayer>) {
    let Some(java) = player.as_java() else {
        return;
    };
    // Only the sidebar goes: resetting the scoreboard would re-send the world's objectives,
    // and the client disconnects on an objective it already has.
    if entry.is_some_and(|entry| !entry.sidebar_lines.is_empty()) {
        java.get_scoreboard().remove_objective(SIDEBAR);
    }
}

// ---------------------------------------------------------------------------------------------
// Ticking
// ---------------------------------------------------------------------------------------------

struct TickHandler(Arc<Shared>);

impl EventHandler<ServerTickEndEvent> for TickHandler {
    async fn handle(&self, server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        let config = self.0.config();
        let tick = {
            let mut state = self.0.state();
            state.tick += 1;
            let now = state.tick;
            state.combat.retain(|_, end| *end > now);
            state
                .left
                .retain(|_, left| now.saturating_sub(*left) <= TELEPORT_GRACE_TICKS);
            state.portal_ready.retain(|_, ready| *ready > now);
            state.tick
        };
        tick_countdowns(&self.0, &config, &server).await;
        let world = server
            .get_all_worlds()
            .into_iter()
            .find(|world| world.get_name() == config.world);
        let players = server.get_all_players();
        // Nobody sees the globe, the NPCs or the mobs of an empty lobby, but they are set up.
        let setting_up = {
            let state = self.0.state();
            !state.npcs_spawned
                || (config.test_globe.enabled && state.globe_loaded_ticks < TEST_GLOBE_DELAY_TICKS)
        };
        let lobby_active = setting_up || players.iter().any(|player| in_hub_world(player, &config));
        if let Some(world) = world.as_ref().filter(|_| lobby_active) {
            let globe_loaded = tick_globe(&config.globe, world, tick).await;
            if globe_loaded && config.test_globe.enabled {
                tick_globe(&config.test_globe.entities, world, tick).await;
                let loaded_ticks = {
                    let mut state = self.0.state();
                    state.globe_loaded_ticks = state.globe_loaded_ticks.saturating_add(1);
                    state.globe_loaded_ticks
                };
                if loaded_ticks == TEST_GLOBE_DELAY_TICKS {
                    spawn_test_globe(&config, &server).await;
                }
            }
            // The NPCs stand next to the globe, so they go up once its chunk is loaded.
            if globe_loaded && !self.0.state().npcs_spawned {
                spawn_npcs(&self.0, &config, &server, world).await;
            }
            tick_npcs(&self.0, &config, &server).await;
            clear_hostile_mobs(world).await;
        }
        if let Some(world) = &world {
            // The seasonal lock: pinned every tick, so the hub clock never moves.
            world.set_time_of_day(config.time_of_day);
            if tick.is_multiple_of(20) && world.is_raining() != config.snowfall {
                world.set_raining(config.snowfall).await;
            }
        }
        if tick.is_multiple_of(20) {
            update_experience(&self.0, &server).await;
            refresh_visibility(&self.0, &server);
        }
        tick_announcements(&self.0, &config, &server, tick);
        let hub_count = players
            .iter()
            .filter(|player| self.0.has_snapshot(&player.get_id().to_string()))
            .count();
        for player in &players {
            tick_player(&self.0, &config, &server, player, tick, hub_count).await;
        }
}
}

async fn tick_player(
    shared: &Shared,
    config: &Config,
    server: &Server,
    player: &Player,
    tick: u64,
    hub_count: usize,
) {
    let id = player.get_id().to_string();
    let in_world = in_hub_world(player, config);
    let (tracked, entered_tick, joining, left_tick, countdown) = {
        let state = shared.state();
        let entry = state.hub.get(&id);
        (
            entry.is_some(),
            entry.map_or(0, |entry| entry.entered_tick),
            state.joining.contains(&id),
            state.left.get(&id).copied(),
            state.countdowns.contains_key(&id),
        )
    };
    let mode = player.get_gamemode();
    if !joining
        && !in_world
        && !in_test_world(player, config)
        && matches!(mode, GameMode::Creative | GameMode::Spectator)
        && !may_leave_survival_mode(player).await
    {
        warn!(player = %player.get_name(), mode = gamemode_name(mode), "Back to survival mode outside the test world");
        player.set_gamemode(GameMode::Survival).await;
    }
    if joining || left_tick.is_some_and(|left| tick.saturating_sub(left) <= TELEPORT_GRACE_TICKS)
    {
        return;
    }
    let settled = tick.saturating_sub(entered_tick) > TELEPORT_GRACE_TICKS;
    if tracked && !in_world && settled && !in_test_world(player, config) {
        info!(player = %player.get_name(), "Left the sandbox without /survival; sending back");
        connect_to_survival(shared, server, player, None).await;
        return;
    }
    if in_test_world(player, config) {
        if !tracked {
            info!(player = %player.get_name(), "In the test world without the hub; storing");
            adopt_in_test_world(shared, config, server, player).await;
        } else if tick.is_multiple_of(100) && mode == GameMode::Creative {
            player.set_allow_flight(true);
        } else if tick.is_multiple_of(20)
            && mode != GameMode::Creative
            && entered_tick != LEAVING_TEST_WORLD
            && !is_op(player)
        {
            player.set_gamemode(GameMode::Creative).await;
        }
        return;
    }
    if !tracked {
        if in_world && !countdown {
            info!(player = %player.get_name(), "Entered the hub world without /hub; storing");
            enter_hub(shared, config, server, player, HubEntry::Switch).await;
        }
        return;
    }
    if !in_world {
        return;
    }

    let (x, y, z) = player.get_position();
    let world = player.get_world();
    // DeluxeHub's `disable_void_death`: back to the lobby location.
    if y < f64::from(world.get_min_y()) - 10.0 {
        player.as_entity().set_fall_distance(0.0);
        player.teleport(
            spot_position(&config.lobby_spawn),
            Some(config.lobby_spawn.yaw),
            Some(config.lobby_spawn.pitch),
            player.get_world(),
        ).await;
    }

    let feet = BlockPos {
        x: x.floor() as i32,
        y: y.floor() as i32,
        z: z.floor() as i32,
    };
    let below = BlockPos {
        y: feet.y - 1,
        ..feet
    };
    let mut state = shared.state();
    let Some(entry) = state.hub.get_mut(&id) else {
        return;
    };

    // DeluxeHub's double jump: flight comes back after a step onto solid ground.
    let moved_vertically = entry.last_block_y != Some(feet.y);
    entry.last_block_y = Some(feet.y);
    let flight_allowed = entry.flight_allowed;
    let jump_player = config.double_jump.enabled
        && matches!(player.get_gamemode(), GameMode::Adventure | GameMode::Survival)
        && !is_op(player);
    let launchpad_ready = config.launchpad.enabled && tick >= entry.launch_ready_tick;
    drop(state);
    if jump_player && moved_vertically && !flight_allowed && world.get_block(below).is_solid {
        set_flight(shared, player, true);
    }

    if launchpad_ready
        && world.get_block(feet).name == config.launchpad.plate
        && world.get_block(below).name == config.launchpad.base
    {
        if let Some(entry) = shared.state().hub.get_mut(&id) {
            entry.launch_ready_tick = tick + LAUNCHPAD_COOLDOWN_TICKS;
        }
        launch(player, config.launchpad.power, config.launchpad.power_y);
    }

    if tick.is_multiple_of(20) {
        let hidden = shared
            .state()
            .hub
            .get(&id)
            .is_some_and(|entry| entry.hide_players);
        if !can_build(player) && !hub_items_intact(config, player, hidden).await {
            give_hub_items(config, player, hidden).await;
        }
        if player.get_food_level() < 20 {
            player.set_food_level(20).await;
        }
    }
    let sidebar_due = {
        let state = shared.state();
        state.hub.get(&id).is_some_and(|entry| {
            tick >= entry.sidebar_from_tick
                && (entry.sidebar_lines.is_empty()
                    || tick.saturating_sub(entry.sidebar_from_tick)
                        .is_multiple_of(config.sidebar.refresh_ticks))
        })
    };
    if sidebar_due {
        update_sidebar(shared, config, hub_count, player);
    }
}

/// The old hub ran on Peaceful. Difficulty is shared between worlds here, so every tick the hub
/// drops the mobs vanilla's `Mob.checkDespawn` discards on Peaceful (`allowed_in_peaceful: false`).
async fn clear_hostile_mobs(world: &World) {
    for entity in world.get_entities() {
        if matches!(
            entity.get_type(),
            EntityType::Blaze
                | EntityType::Bogged
                | EntityType::Breeze
                | EntityType::CaveSpider
                | EntityType::Creaking
                | EntityType::Creeper
                | EntityType::Drowned
                | EntityType::ElderGuardian
                | EntityType::Enderman
                | EntityType::Endermite
                | EntityType::Evoker
                | EntityType::Ghast
                | EntityType::Giant
                | EntityType::Guardian
                | EntityType::Hoglin
                | EntityType::Husk
                | EntityType::Illusioner
                | EntityType::MagmaCube
                | EntityType::Parched
                | EntityType::Phantom
                | EntityType::PiglinBrute
                | EntityType::Pillager
                | EntityType::Ravager
                | EntityType::Silverfish
                | EntityType::Skeleton
                | EntityType::Slime
                | EntityType::Spider
                | EntityType::Stray
                | EntityType::Vex
                | EntityType::Vindicator
                | EntityType::Warden
                | EntityType::Witch
                | EntityType::Wither
                | EntityType::WitherSkeleton
                | EntityType::Zoglin
                | EntityType::Zombie
                | EntityType::ZombieVillager
                | EntityType::ZombifiedPiglin
        ) {
            entity.remove();
        }
    }
}

fn set_flight(shared: &Shared, player: &Player, allowed: bool) {
    if let Some(entry) = shared.state().hub.get_mut(&player.get_id().to_string()) {
        entry.flight_allowed = allowed;
    }
    player.set_allow_flight(allowed);
}

/// DeluxeHub's launch: the look direction times `power`, with a fixed upward speed.
fn launch(player: &Player, power: f64, power_y: f64) {
    let yaw = f64::from(player.get_yaw()).to_radians();
    let pitch = f64::from(player.get_pitch()).to_radians();
    let (x, z) = (-yaw.sin() * pitch.cos(), yaw.cos() * pitch.cos());
    player.set_velocity((x * power, power_y, z * power));
    player.play_sound(Sound::EntityBatTakeoff, SoundCategory::Master, 1.0, 1.0);
}

/// DeluxeHub's AutoBroadcast: the announcements in turn, to the lobby.
fn tick_announcements(shared: &Shared, config: &Config, server: &Server, tick: u64) {
    let announcements = &config.announcements;
    if !announcements.enabled || announcements.messages.is_empty() || tick < ANNOUNCEMENT_FIRST_DELAY_TICKS {
        return;
    }
    if !(tick - ANNOUNCEMENT_FIRST_DELAY_TICKS).is_multiple_of(announcements.delay_seconds * 20) {
        return;
    }
    let hub = players_on(shared, server, true, None);
    let index = {
        let mut state = shared.state();
        if state.announcement >= announcements.messages.len() {
            state.announcement = 0;
        }
        if hub.len() < announcements.required_players {
            return;
        }
        let index = state.announcement;
        state.announcement += 1;
        index
    };
    for player in &hub {
        for line in &announcements.messages[index] {
            player.send_system_message(announcement_line(line), false);
        }
        player.play_sound(Sound::BlockNoteBlockPling, SoundCategory::Master, 1.0, 1.0);
    }
}

// ---------------------------------------------------------------------------------------------
// Globe and NPCs
// ---------------------------------------------------------------------------------------------

/// The globe: it bobs and turns, and its labels and click box follow it.
async fn tick_globe(globe: &GlobeConfig, world: &World, tick: u64) -> bool {
    let find = |uuid: &str| world.get_entity_by_uuid(parse_uuid(uuid)?);
    let Some(item) = find(&globe.item) else {
        return false;
    };
    let others = [
        (&globe.title, globe.title_y_offset),
        (&globe.subtitle, globe.subtitle_y_offset),
        (&globe.interaction, globe.click_y_offset),
    ]
    .into_iter()
    .filter_map(|(uuid, offset)| Some((find(uuid)?, offset)));
    let (x, _, z) = item.get_position();
    let y = globe.base_y + (tick as f64 * 0.05).sin() * 0.2;
    let yaw = item.get_yaw() + 2.0;
    item.teleport((x, y, z), item.get_world()).await;
    item.set_rotation(yaw, item.get_pitch());
    for (entity, offset) in others {
        entity.teleport((x, y + offset, z), entity.get_world()).await;
        entity.set_rotation(yaw, entity.get_pitch());
    }
    true
}

/// The globe of the test world, next to the main one, re-created on every start.
async fn spawn_test_globe(config: &Config, server: &Server) {
    let test = &config.test_globe;
    let globe = &test.entities;
    let at = &config.globe.item;
    let (x, y, z) = (test.x, globe.base_y, test.z);
    let tags = "Tags:[hub_test_globe],Invulnerable:1b,NoGravity:1b,Silent:1b";
    let label = |uuid: &str, offset: f64, scale: f64, text: String| {
        format!(
            "execute at {at} run summon minecraft:text_display {x} {y} {z} {{UUID:{uuid},{tags},\
             billboard:\"center\",alignment:\"center\",background:1073741824,shadow:1b,line_width:240,\
             interpolation_duration:2,text:{text},transformation:{{left_rotation:[0f,0f,0f,1f],\
             right_rotation:[0f,0f,0f,1f],scale:[{scale}f,{scale}f,1f],translation:[0f,0f,0f]}}}}",
            uuid = uuid_nbt(uuid),
            y = y + offset,
        )
    };
    let commands = [
        // Left over from the previous start.
        format!("execute at {at} run kill @e[tag=hub_test_globe,distance=..32]"),
        format!(
            "execute at {at} run summon minecraft:item_display {x} {y} {z} {{UUID:{uuid},{tags},\
             interpolation_duration:2,item:{{id:\"minecraft:player_head\",count:1,components:{{\
             \"minecraft:profile\":{{properties:[{{name:\"textures\",value:\"{skin}\"}}]}}}}}},\
             transformation:{{left_rotation:[0f,0f,0f,1f],right_rotation:[0f,0f,0f,1f],\
             scale:[3f,3f,3f],translation:[0f,0f,0f]}}}}",
            uuid = uuid_nbt(&globe.item),
            skin = test.skin_value,
        ),
        label(
            &globe.title,
            globe.title_y_offset,
            1.6,
            format!(
                "{{text:\"{}\",color:\"{}\",bold:1b}}",
                test.title, test.title_color
            ),
        ),
        label(
            &globe.subtitle,
            globe.subtitle_y_offset,
            1.05,
            format!("{{text:\"{}\",color:\"yellow\"}}", test.subtitle),
        ),
        format!(
            "execute at {at} run summon minecraft:interaction {x} {y} {z} {{UUID:{uuid},{tags},\
             width:1.5f,height:1.5f,response:1b}}",
            y = y + globe.click_y_offset,
            uuid = uuid_nbt(&globe.interaction),
        ),
    ];
    for command in commands {
        server.execute_command(command, ServerCommandSender::Console).await;
    }
}

fn parse_uuid(uuid: &str) -> Option<Uuid> {
    let value = u128::from_str_radix(&uuid.replace('-', ""), 16).ok()?;
    Some(Uuid {
        high: (value >> 64) as u64,
        low: value as u64,
    })
}

/// A uuid as the int array that entity data uses.
fn uuid_nbt(uuid: &str) -> String {
    let hex: String = uuid.chars().filter(char::is_ascii_hexdigit).collect();
    let parts: Vec<String> = hex
        .as_bytes()
        .chunks(8)
        .filter_map(|part| std::str::from_utf8(part).ok())
        .filter_map(|part| u32::from_str_radix(part, 16).ok())
        .map(|part| part.cast_signed().to_string())
        .collect();
    format!("[I;{}]", parts.join(","))
}

/// The two Citizens NPCs, as mannequins with the same skins, re-created on every start.
async fn spawn_npcs(shared: &Shared, config: &Config, server: &Server, world: &World) {
    shared.state().npcs_spawned = true;
    for entity in world.get_entities() {
        if entity.get_type() == EntityType::Mannequin {
            entity.remove();
        }
    }
    for npc in &config.npcs {
        let name = npc.name.replace('"', "");
        let command = format!(
            "execute at {globe} run summon minecraft:mannequin {x} {y} {z} \
             {{Rotation:[{yaw}f,{pitch}f],CustomName:{{text:\"{name}\",color:\"white\"}},\
             CustomNameVisible:1b,Invulnerable:1b,immovable:1b,hide_description:1b,\
             profile:{{name:\"{name}\",properties:[{{name:\"textures\",value:\"{value}\",\
             signature:\"{signature}\"}}]}}}}",
            globe = config.globe.item,
            x = npc.x,
            y = npc.y,
            z = npc.z,
            yaw = npc.yaw,
            pitch = npc.pitch,
            value = npc.skin_value,
            signature = npc.skin_signature,
        );
        server.execute_command(command, ServerCommandSender::Console).await;
    }
    let mut npcs = Vec::new();
    for npc in &config.npcs {
        let mut found = None;
        for entity in world.get_entities() {
            if entity.get_type() != EntityType::Mannequin {
                continue;
            }
            let (x, y, z) = entity.get_position();
            if (x - npc.x).abs() < 0.01 && (y - npc.y).abs() < 0.01 && (z - npc.z).abs() < 0.01 {
                found = Some(entity);
                break;
            }
        }
        match found {
            Some(entity) => npcs.push(Npc {
                entity_id: entity.get_id() as i32,
                eye: (npc.x, npc.y + f64::from(entity.get_eye_height()), npc.z),
                head: None,
            }),
            None => warn!(npc = %npc.name, "Could not spawn a hub NPC"),
        }
    }
    shared.state().npcs = npcs;
}

fn angle_byte(degrees: f32) -> u8 {
    ((degrees * 256.0 / 360.0).floor() as i32 & 0xff) as u8
}

/// Citizens' LookClose, head only: each NPC turns its head to the closest lobby player in range.
async fn tick_npcs(shared: &Shared, config: &Config, server: &Server) {
    let npcs = shared.state().npcs.clone();
    if npcs.is_empty() {
        return;
    }
    let viewers: Vec<Player> = server
        .get_all_players()
        .into_iter()
        .filter(|player| in_hub_world(player, config))
        .collect();
    let range_sq = config.npc_look_range * config.npc_look_range;
    for (index, Npc { entity_id, eye, head }) in npcs.into_iter().enumerate() {
        let target = viewers
            .iter()
            .map(|player| {
                let (x, y, z) = player.get_position();
                let eye_y = y + f64::from(player.as_entity().get_eye_height());
                let (dx, dy, dz) = (x - eye.0, eye_y - eye.1, z - eye.2);
                (dx * dx + dy * dy + dz * dz, (dx, dy, dz))
            })
            .filter(|(distance, _)| *distance <= range_sq)
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let Some((_, (dx, dy, dz))) = target else {
            continue;
        };
        let yaw = (dz.atan2(dx).to_degrees() - 90.0) as f32;
        let pitch = (-dy.atan2(dx.hypot(dz)).to_degrees()) as f32;
        let new_head = (angle_byte(yaw), angle_byte(pitch));
        if head == Some(new_head) {
            continue;
        }
        if let Some(npc) = shared.state().npcs.get_mut(index) {
            npc.head = Some(new_head);
        }
        let body = config
            .npcs
            .get(index)
            .map_or(0, |npc| angle_byte(npc.yaw));
        for viewer in &viewers {
            if let Some(java) = viewer.as_java() {
                java.send_packet(ClientboundPacket::CHeadRot(CHeadRot {
                    entity_id,
                    head_yaw: new_head.0,
                })).await;
                java.send_packet(ClientboundPacket::CUpdateEntityRot(CUpdateEntityRot {
                    entity_id,
                    yaw: body,
                    pitch: new_head.1,
                    on_ground: true,
                })).await;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Join and leave
// ---------------------------------------------------------------------------------------------

struct JoinHandler(Arc<Shared>);

impl EventHandler<PlayerJoinEvent> for JoinHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerJoinEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        // Every join line comes from here, per side, the way each server sent its own.
        event.cancelled = true;
        let player = &event.player;
        let uuid = player.get_id();
        let id = uuid.to_string();
        // Everyone joins on the hub spawn, new and returning players alike.
        self.0.state().joining.insert(id.clone());
        self.0.snapshots().remove(&id);
        let shared = Arc::clone(&self.0);
        // Give the join a few ticks to finish (spawn, inventory) before moving the player.
        schedule_delayed_task(5, move |server| async move {
            shared.state().joining.remove(&id);
            let Some(player) = server.get_player_by_uuid(uuid) else {
                return;
            };
            let config = shared.config();
            rejoin(&shared, &config, &server, &player).await;
        });
        let _ = event_ref.set(event);
}
}

/// A returning player comes back where they logged out: in the test world or a survival
/// world. New players, and players who left on the lobby, join on the hub spawn.
async fn rejoin(shared: &Shared, config: &Config, server: &Server, player: &Player) {
    let id = player.get_id().to_string();
    let name = player.get_name();
    let returning = shared.state().hub_seen.contains(&id);
    let on_hub_side = shared.has_snapshot(&id);
    if returning && on_hub_side && in_test_world(player, config) {
        track_in_test_world(shared, config, &id);
        // The world may have been replaced since, with a hill where the player stood.
        let (x, y, z) = player.get_position();
        let head = BlockPos {
            x: x.floor() as i32,
            y: (y + 1.0).floor() as i32,
            z: z.floor() as i32,
        };
        if player.get_world().get_block(head).is_solid {
            let spawn = &config.test_world.spawn;
            player.teleport(
                spot_position(spawn),
                Some(spawn.yaw),
                Some(spawn.pitch),
                player.get_world(),
            ).await;
        }
        shared.set_last_server(&id, LAST_SERVER_LOBBY);
        send_to(
            &players_on(shared, server, true, None),
            &TextComponent::text(&format!("{name} joined the hub")).color_named(NamedColor::Green),
        );
        refresh_visibility(shared, server);
        return;
    }
    if returning && !on_hub_side && !in_hub_world(player, config) {
        shared.set_last_server(&id, LAST_SERVER_SURVIVAL);
        send_to(
            &players_on(shared, server, false, None),
            &vanilla_join_message(&name),
        );
        refresh_visibility(shared, server);
        return;
    }
    enter_hub(shared, config, server, player, HubEntry::Join).await;
}

struct LeaveHandler(Arc<Shared>);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        event.cancelled = true;
        let id = event.player.get_id().to_string();
        let name = event.player.get_name();
        let on_hub = self.0.has_snapshot(&id);
        {
            let mut state = self.0.state();
            state.hub.remove(&id);
            state.countdowns.remove(&id);
            state.combat.remove(&id);
            state.open_menus.remove(&id);
            state.joining.remove(&id);
            state.left.remove(&id);
        }
        if !on_hub {
            send_to(
                &players_on(&self.0, &server, false, Some(&id)),
                &vanilla_left_message(&name),
            );
        }
        // The proxy tells both servers.
        let everyone: Vec<Player> = server
            .get_all_players()
            .into_iter()
            .filter(|player| player.get_id().to_string() != id)
            .collect();
        send_to(
            &everyone,
            &TextComponent::text(&format!("{name} left the game")).color_named(NamedColor::Gray),
        );
        self.0.set_last_server(
            &id,
            if on_hub {
                LAST_SERVER_LOBBY
            } else {
                LAST_SERVER_SURVIVAL
            },
        );
        let _ = event_ref.set(event);
}
}

// ---------------------------------------------------------------------------------------------
// Protection
// ---------------------------------------------------------------------------------------------

struct DamageHandler(Arc<Shared>);

impl EventHandler<EntityDamageEvent> for DamageHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, EntityDamageEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        if player_by_entity_id(&server, event.entity_id)
            .is_some_and(|player| in_hub_world(&player, &config))
        {
            event.cancelled = true;
            let _ = event_ref.set(event);
        }
}
}

struct PvpHandler(Arc<Shared>);

impl EventHandler<EntityDamageByEntityEvent> for PvpHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, EntityDamageByEntityEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let victim = player_by_entity_id(&server, event.entity_id);
        let attacker = player_by_entity_id(&server, event.damager_id);
        if let Some(victim) = victim.as_ref().filter(|player| in_hub_world(player, &config)) {
            event.cancelled = true;
            // DeluxeHub tells the victim, unless the attacker may fight here.
            if !attacker.as_ref().is_some_and(is_op) {
                let id = victim.get_id().to_string();
                let send = {
                    let mut state = self.0.state();
                    let tick = state.tick;
                    state.hub.get_mut(&id).is_some_and(|entry| {
                        let ready = tick >= entry.pvp_message_tick;
                        if ready {
                            entry.pvp_message_tick = tick + PROTECTION_MESSAGE_COOLDOWN_TICKS;
                        }
                        ready
                    })
                };
                if send {
                    victim.send_system_message(config.text(&config.messages.pvp), false);
                }
            }
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        if event.cancelled || event.damage <= 0.0 || event.entity_id == event.damager_id {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        if let Some(victim) = &victim {
            let by_mob = attacker.is_some()
                || victim
                    .get_world()
                    .get_entity_by_id(event.damager_id)
                    .is_some_and(|entity| entity.is_mob());
            if by_mob {
                mark_combat(&self.0, victim);
            }
        }
        if let Some(attacker) = &attacker {
            mark_combat(&self.0, attacker);
        }
        let _ = event_ref.set(event);
}
}

struct FoodHandler(Arc<Shared>);

impl EventHandler<FoodLevelChangeEvent> for FoodHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, FoodLevelChangeEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        // Only hunger loss: the hub's own top-up to 20 must go through.
        if let Some(player) = player_by_entity_id(&server, event.entity_id)
            && in_hub_world(&player, &config)
            && event.food_level < player.get_food_level()
        {
            event.cancelled = true;
            let _ = event_ref.set(event);
        }
}
}

struct DropHandler(Arc<Shared>);

impl EventHandler<PlayerDropItemEvent> for DropHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerDropItemEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if in_hub_world(&event.player, &self.0.config()) {
            event.cancelled = true;
        }
        let _ = event_ref.set(event);
}
}

struct TrampleHandler(Arc<Shared>);

impl EventHandler<EntityChangeBlockEvent> for TrampleHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, EntityChangeBlockEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        if player_by_entity_id(&server, event.entity_id)
            .is_some_and(|player| in_hub_world(&player, &config))
        {
            event.cancelled = true;
            let _ = event_ref.set(event);
        }
}
}

struct PickupHandler(Arc<Shared>);

impl EventHandler<EntityPickupItemEvent> for PickupHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, EntityPickupItemEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let Some(player) = player_by_entity_id(&server, event.entity_id)
            .filter(|player| in_hub_world(player, &config) && !is_op(player))
        else {
            return;
        };
        event.cancelled = true;
        let id = player.get_id().to_string();
        let send = {
            let mut state = self.0.state();
            let tick = state.tick;
            state.hub.get_mut(&id).is_some_and(|entry| {
                let ready = tick >= entry.pickup_message_tick;
                if ready {
                    entry.pickup_message_tick = tick + PROTECTION_MESSAGE_COOLDOWN_TICKS;
                }
                ready
            })
        };
        if send {
            player.send_system_message(config.text(&config.messages.item_pickup), false);
        }
        let _ = event_ref.set(event);
}
}

struct SwapHandler(Arc<Shared>);

impl EventHandler<PlayerSwapHandsEvent> for SwapHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerSwapHandsEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if in_hub_world(&event.player, &self.0.config()) {
            event.cancelled = true;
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
        let config = self.0.config();
        if event
            .player
            .as_ref()
            .is_some_and(|player| in_hub_world(player, &config) && !can_build(player))
        {
            event.cancelled = true;
        }
        let _ = event_ref.set(event);
}
}

struct PlaceHandler(Arc<Shared>);

impl EventHandler<BlockPlaceEvent> for PlaceHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, BlockPlaceEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if in_hub_world(&event.player, &self.0.config()) && !can_build(&event.player) {
            event.cancelled = true;
        }
        let _ = event_ref.set(event);
}
}

// ---------------------------------------------------------------------------------------------
// Commands and chat
// ---------------------------------------------------------------------------------------------

/// Vanilla's answer to an unknown command, with the context line under it.
/// Commands that stay with the console even in the sandbox: they run the server, or can act in
/// another world or as someone else.
const SANDBOX_DENIED_COMMANDS: &[&str] = &[
    "op",
    "deop",
    "stop",
    "ban",
    "banip",
    "banlist",
    "pardon",
    "pardonip",
    "kick",
    "whitelist",
    "save-all",
    "save-on",
    "save-off",
    "reload",
    "setidletimeout",
    "transfer",
    "execute",
    "function",
    "datapack",
    "debug",
    "perf",
    "defaultgamemode",
    "tick",
    "test",
    "schedule",
    "dialog",
    "return",
    "compute",
    "stopwatch",
];

/// Gives the sandbox its operator commands. Elsewhere the permissions stay as they are, which
/// for nobody being an operator means none.
struct PermissionHandler;

impl EventHandler<PlayerPermissionCheckEvent> for PermissionHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerPermissionCheckEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if let Some(command) = event.permission.strip_prefix("minecraft:command.")
            && !SANDBOX_DENIED_COMMANDS.contains(&command)
            && in_sandbox_world(&event.player.get_world().get_name())
        {
            event.permission_result = true;
        }
        let _ = event_ref.set(event);
}
}

/// Whether a command names players or entities that may be outside the sandbox: another
/// world's player by name, or a selector that reaches every world. Selectors with a distance or
/// box stay in the world of the command.
fn targets_outside_sandbox(server: &Server, command: &str) -> bool {
    let lower = command.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '@' {
            let kind = chars.get(index + 1).copied();
            let mut end = index + 2;
            let mut arguments = String::new();
            if chars.get(end) == Some(&'[') {
                let mut depth = 0;
                while let Some(&c) = chars.get(end) {
                    if c == '[' {
                        depth += 1;
                    } else if c == ']' {
                        depth -= 1;
                        if depth == 0 {
                            end += 1;
                            break;
                        }
                    }
                    arguments.push(c);
                    end += 1;
                }
            }
            let reaches_every_world = matches!(kind, Some('a' | 'e' | 'r' | 'p'))
                && !["distance=", "dx=", "dy=", "dz=", "x=", "y=", "z="]
                    .iter()
                    .any(|limit| arguments.contains(limit));
            if reaches_every_world {
                return true;
            }
            index = end;
        } else {
            index += 1;
        }
    }
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .collect();
    server.get_all_players().iter().any(|player| {
        !in_sandbox_world(&player.get_world().get_name())
            && words.contains(&player.get_name().to_lowercase().as_str())
    })
}

fn unknown_command(command: &str) -> [TextComponent; 2] {
    [
        TextComponent::translate("command.unknown.command", vec![]).color_named(NamedColor::Red),
        TextComponent::text("").color_named(NamedColor::Red).add_child(
            TextComponent::text("")
                .color_named(NamedColor::Gray)
                .click_suggest_command(&format!("/{command}"))
                .add_child(
                    TextComponent::text(command)
                        .color_named(NamedColor::Red)
                        .underlined(true),
                )
                .add_child(
                    TextComponent::translate("command.context.here", vec![])
                        .color_named(NamedColor::Red)
                        .italic(true),
                ),
        ),
    ]
}

struct CommandHandlerEvent(Arc<Shared>);

impl EventHandler<PlayerCommandPreprocessEvent> for CommandHandlerEvent {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerCommandPreprocessEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let command = event.command.trim().trim_start_matches('/').to_string();
        let root = command
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_lowercase();
        if in_sandbox_world(&event.player.get_world().get_name())
            && targets_outside_sandbox(&server, &command)
        {
            event.cancelled = true;
            event.player.send_system_message(
                TextComponent::text("That command could reach players outside the sandbox.")
                    .color_named(NamedColor::Red),
                false,
            );
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        if !self.0.has_snapshot(&event.player.get_id().to_string()) {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        if !is_op(&event.player)
            && config
                .blocked_commands
                .contains(&format!("/{}", command.to_lowercase()))
        {
            event.cancelled = true;
            event
                .player
                .send_system_message(config.text(&config.messages.command_blocked), false);
        } else if config.survival_commands.contains(&root) {
            event.cancelled = true;
            for line in unknown_command(&command) {
                event.player.send_system_message(line, false);
            }
        }
        let _ = event_ref.set(event);
}
}

struct ChatHandler(Arc<Shared>);

impl EventHandler<PlayerChatEvent> for ChatHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerChatEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let player = &event.player;
        if event.cancelled || is_op(player) || !self.0.has_snapshot(&player.get_id().to_string()) {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        let message = event.message.trim().to_string();
        let lower = message.to_lowercase();
        if !config
            .blocked_words
            .iter()
            .any(|word| lower.contains(&word.to_lowercase()))
        {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        // DeluxeHub's anti-swear.
        event.cancelled = true;
        player.send_system_message(config.text(&config.messages.anti_swear_blocked), false);
        let notice = config.messages.anti_swear_notify
            .replace("{player}", &player.get_name())
            .replace("{word}", &message);
        for admin in players_on(&self.0, &server, true, None).iter().filter(|other| is_op(other)) {
            admin.send_system_message(config.text(&notice), false);
        }
        let _ = event_ref.set(event);
}
}

// ---------------------------------------------------------------------------------------------
// Double jump
// ---------------------------------------------------------------------------------------------

struct FlightHandler(Arc<Shared>);

impl EventHandler<PlayerToggleFlightEvent> for FlightHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerToggleFlightEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let player = &event.player;
        if !config.double_jump.enabled
            || !event.is_flying
            || is_op(player)
            || !in_hub_world(player, &config)
            || !matches!(player.get_gamemode(), GameMode::Adventure | GameMode::Survival)
        {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        event.cancelled = true;
        let (x, y, z) = player.get_position();
        let below = BlockPos {
            x: x.floor() as i32,
            y: (y - 1.0).floor() as i32,
            z: z.floor() as i32,
        };
        if player.get_world().get_block(below).is_solid {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        let id = player.get_id().to_string();
        let wait = {
            let mut state = self.0.state();
            let tick = state.tick;
            let Some(entry) = state.hub.get_mut(&id) else {
                {
            let _ = event_ref.set(event);
            return;
        }
            };
            if tick < entry.jump_ready_tick {
                Some((entry.jump_ready_tick - tick).div_ceil(20))
            } else {
                entry.jump_ready_tick = tick + config.double_jump.cooldown_seconds * 20;
                None
            }
        };
        if let Some(left) = wait {
            player.send_system_message(
                config.text(
                    &config
                        .messages
                        .double_jump_cooldown
                        .replace("{time}", &left.to_string()),
                ),
                false,
            );
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        launch(player, config.double_jump.power, config.double_jump.power_y);
        set_flight(&self.0, player, false);
        let _ = event_ref.set(event);
}
}

// ---------------------------------------------------------------------------------------------
// Hub items, the server selector and the globe
// ---------------------------------------------------------------------------------------------

struct InteractHandler(Arc<Shared>);

#[derive(Clone, Copy)]
enum HubAction {
    Info,
    Selector,
    Hider,
}

impl EventHandler<PlayerInteractEvent> for InteractHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerInteractEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if !matches!(
            event.action,
            InteractAction::RightClickAir | InteractAction::RightClickBlock
        ) {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        let config = self.0.config();
        let player = &event.player;
        if !in_hub_world(player, &config) {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        // Nothing to use in the hub unless building, but the globe can be clicked.
        let aiming_at_globe = player
            .as_entity()
            .get_target_entity(6.0)
            .is_some_and(|entity| {
                let uuid = entity.get_uuid().to_string();
                uuid == config.globe.interaction || uuid == config.test_globe.entities.interaction
            });
        if !aiming_at_globe && !can_build(player) {
            event.cancelled = true;
        }
        let slot = player.get_selected_slot();
        let items = &config.items;
        let held = match player.get_inventory_item(slot) {
            Some(stack) => item_id(&stack).await,
            None => String::new(),
        };
        let id = player.get_id().to_string();
        let uuid = player.get_id();
        let action = if slot == items.info.slot && held == items.info.material {
            HubAction::Info
        } else if slot == items.selector.slot && held == items.selector.material {
            HubAction::Selector
        } else if slot == items.hider_shown.slot
            && (held == items.hider_shown.material || held == items.hider_hidden.material)
        {
            HubAction::Hider
        } else {
            {
            let _ = event_ref.set(event);
            return;
        }
        };
        event.cancelled = true;
        {
            let mut state = self.0.state();
            let tick = state.tick;
            let Some(entry) = state.hub.get_mut(&id) else {
                {
            let _ = event_ref.set(event);
            return;
        }
            };
            if tick < entry.item_used_tick + ITEM_USE_DEBOUNCE_TICKS {
                {
            let _ = event_ref.set(event);
            return;
        }
            }
            entry.item_used_tick = tick;
        }
        let shared = Arc::clone(&self.0);
        // Act on the next tick, outside the interact handling.
        schedule_delayed_task(1, move |server| async move {
            let Some(player) = server.get_player_by_uuid(uuid) else {
                return;
            };
            let config = shared.config();
            match action {
                HubAction::Info => {
                    for line in &config.items.info_messages {
                        player.send_system_message(config.text(line), false);
                    }
                }
                HubAction::Selector => open_selector(&shared, &config, &player).await,
                HubAction::Hider => toggle_hider(&shared, &config, &server, &player).await,
            }
        });
        let _ = event_ref.set(event);
}
}

struct EntityInteractHandler(Arc<Shared>);

impl EventHandler<PlayerInteractEntityEvent> for EntityInteractHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerInteractEntityEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let player = &event.player;
        if !in_hub_world(player, &config) {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        let entity = player
            .get_world()
            .get_entities()
            .into_iter()
            .find(|entity| entity.get_id() as i32 == event.entity_id);
        let Some(uuid) = entity.map(|entity| entity.get_uuid().to_string()) else {
            {
            let _ = event_ref.set(event);
            return;
        }
        };
        let globe = &config.globe;
        let test_globe = &config.test_globe.entities;
        let to_test = uuid == test_globe.interaction;
        if [&globe.title, &globe.subtitle, &test_globe.title, &test_globe.subtitle]
            .contains(&&uuid)
        {
            event.cancelled = true;
        } else if uuid == globe.interaction || to_test {
            event.cancelled = true;
            let id = player.get_id().to_string();
            let ready = {
                let mut state = self.0.state();
                let tick = state.tick;
                if state.portal_ready.get(&id).is_some_and(|&ready| ready > tick) {
                    false
                } else {
                    state.portal_ready.insert(id, tick + PORTAL_COOLDOWN_TICKS);
                    true
                }
            };
            if ready {
                let shared = Arc::clone(&self.0);
                let uuid = player.get_id();
                schedule_delayed_task(1, move |server| async move {
                    if let Some(player) = server.get_player_by_uuid(uuid) {
                        if !to_test {
                            connect_to_survival(&shared, &server, &player, None).await;
                        } else if can_use_test_world(&shared.config(), &player) {
                            enter_test_world(&shared, &server, &player).await;
                        }
                    }
                });
            }
        }
        let _ = event_ref.set(event);
}
}

async fn toggle_hider(shared: &Shared, config: &Config, server: &Server, player: &Player) {
    let id = player.get_id().to_string();
    let hidden = {
        let mut state = shared.state();
        let tick = state.tick;
        let Some(entry) = state.hub.get_mut(&id) else {
            return;
        };
        if tick < entry.hider_ready_tick {
            let left = (entry.hider_ready_tick - tick).div_ceil(20);
            drop(state);
            player.send_system_message(
                config.text(&config.messages.cooldown.replace("{time}", &left.to_string())),
                false,
            );
            return;
        }
        entry.hider_ready_tick = tick + config.items.hider_cooldown_seconds * 20;
        entry.hide_players = !entry.hide_players;
        entry.hide_players
    };
    refresh_visibility(shared, server);
    let message = if hidden {
        &config.messages.hider_hidden
    } else {
        &config.messages.hider_shown
    };
    player.send_system_message(config.text(message), false);
    let hider = if hidden {
        &config.items.hider_hidden
    } else {
        &config.items.hider_shown
    };
    player.set_inventory_item(hider.slot, Some(item(hider, config).await)).await;
}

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

async fn open_selector(shared: &Shared, config: &Config, player: &Player) {
    let selector = &config.selector;
    let gui = Gui::new(menu_screen(selector.rows), config.text(&selector.title));
    gui.set_allow_grab_items(false).await;
    gui.set_allow_put_items(false).await;
    let size = (selector.rows * 9) as u32;
    let test_entry = can_use_test_world(config, player).then_some(&config.test_world.entry);
    for slot in 0..size {
        let entry = selector
            .entries
            .iter()
            .find(|entry| entry.slot == slot)
            .or_else(|| {
                config
                    .extra_worlds
                    .iter()
                    .map(|extra| &extra.entry)
                    .find(|entry| entry.slot == slot)
            })
            .or(test_entry.filter(|entry| entry.slot == slot));
        let stack = match entry {
            Some(entry) => item(
                &HubItem {
                    slot: 0,
                    material: entry.material.clone(),
                    name: entry.name.clone(),
                    lore: entry.lore.clone(),
                },
                config,
            ).await,
            // DeluxeHub's filler has no name of its own.
            None => ItemStack::new(&selector.filler, 1),
        };
        gui.set_item(slot, stack).await;
    }
    player.open_gui(gui).await;
    // Set after opening: opening closes the previous menu, which clears its entry.
    shared
        .state()
        .open_menus
        .insert(player.get_id().to_string());
}

struct ClickHandler(Arc<Shared>);

impl EventHandler<InventoryClickEvent> for ClickHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryClickEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let uuid = event.player.get_id();
        let id = uuid.to_string();
        let menu_open = self.0.state().open_menus.contains(&id);
        if !menu_open {
            // DeluxeHub's `disable_inventory_movement`.
            if in_hub_world(&event.player, &config) && !can_build(&event.player) {
                event.cancelled = true;
            }
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        // Nothing in the selector can be moved.
        event.cancelled = true;
        let slot = u32::try_from(event.slot).ok();
        let is_entry =
            slot.is_some_and(|slot| config.selector.entries.iter().any(|entry| entry.slot == slot));
        let extra = config
            .extra_worlds
            .iter()
            .find(|extra| slot == Some(extra.entry.slot))
            .map(|extra| extra.world.clone());
        let is_test = !is_entry
            && extra.is_none()
            && slot == Some(config.test_world.entry.slot)
            && can_use_test_world(&config, &event.player);
        if !is_entry && !is_test && extra.is_none() {
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        let shared = Arc::clone(&self.0);
        // `[CLOSE]` and `[PROXY] survival`, on the next tick, outside the click handling.
        schedule_delayed_task(1, move |server| async move {
            let Some(player) = server.get_player_by_uuid(uuid) else {
                return;
            };
            player.close_inventory().await;
            if is_test {
                enter_test_world(&shared, &server, &player).await;
            } else {
                // The main entry always leads to the main world, an extra one to its own.
                let target = extra.as_deref().unwrap_or(MAIN_GROUP);
                connect_to_survival(&shared, &server, &player, Some(target)).await;
            }
        });
        let _ = event_ref.set(event);
}
}

struct CloseHandler(Arc<Shared>);

impl EventHandler<InventoryCloseEvent> for CloseHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryCloseEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        self.0
            .state()
            .open_menus
            .remove(&event.player.get_id().to_string());
        let _ = event_ref.set(event);
}
}

pumpkin_plugin_api::register_plugin!(HubPlugin);

struct DeathHandler(Arc<Shared>);

impl EventHandler<PlayerDeathEvent> for DeathHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerDeathEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        self.0
            .state()
            .dead
            .insert(event.player.get_id().to_string());
        let _ = event_ref.set(event);
}
}

/// Keeps the test world apart from survival, whatever moves the player. False when the survival
/// state could not be saved, so the move has to be stopped.
async fn guard_test_world(
    shared: &Shared,
    config: &Config,
    player: &Player,
    from: &str,
    to: &str,
) -> bool {
    let (from_test, to_test) = (in_test_group(config, from), in_test_group(config, to));
    if from_test == to_test {
        return true;
    }
    let uuid = player.get_id();
    let id = uuid.to_string();
    let from_hub = world_in_group(from, &config.world);
    let to_hub = world_in_group(to, &config.world);
    if to_test {
        if !from_hub && !shared.has_snapshot(&id) {
            // The player is still in survival here, so this stores where to come back to.
            let saved =
                take_snapshot(player).await.and_then(|snapshot| shared.write_snapshot(&id, &snapshot));
            if let Err(reason) = saved {
                error!(player = %player.get_name(), %reason, "Could not save the survival state for the test world");
                return false;
            }
        }
        track_in_test_world(shared, config, &id);
        if let Err(reason) = settle_in_test_world(shared, player).await {
            error!(player = %player.get_name(), %reason, "Could not set up a player for the test world");
            return false;
        }
    } else if to_hub {
        player.set_gamemode(GameMode::Adventure).await;
        give_hub_items(config, player, false).await;
    } else if let Some(entry) = shared.state().hub.get_mut(&id) {
        // Not through `/survival`, which takes the player off the hub first. Nothing from the
        // test world comes along; the tick gives the survival state back on arrival.
        entry.entered_tick = LEAVING_TEST_WORLD;
    } else {
        return true;
    }
    if !to_test && !to_hub {
        player.set_gamemode(GameMode::Survival).await;
        player.get_inventory().clear_all().await;
        player.clear_ender_chest().await;
        player.clear_effects();
    }
    true
}

/// Where a player who died in `world` respawns when there is no bed: inside the same group, so
/// the hub, the test world and the extra worlds never throw a dead player into another
/// inventory's world.
fn respawn_spot(config: &Config, world: &str) -> Option<(String, Spot)> {
    if world_in_group(world, &config.world) {
        return Some((config.world.clone(), config.spawn.clone()));
    }
    if config.test_world.enabled && world_in_group(world, &config.test_world.world) {
        return Some((config.test_world.world.clone(), config.test_world.spawn.clone()));
    }
    config
        .extra_worlds
        .iter()
        .find(|extra| world_in_group(world, &extra.world))
        .map(|extra| (extra.world.clone(), extra.spawn.clone()))
}

struct RespawnWorldHandler(Arc<Shared>);

impl EventHandler<PlayerChangeWorldEvent> for RespawnWorldHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerChangeWorldEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        let config = self.0.config();
        let id = event.player.get_id().to_string();
        let from = event.previous_world.get_name();
        let to = event.new_world.get_name();
        let (dead, tracked) = {
            let state = self.0.state();
            (state.dead.contains(&id), state.hub.contains_key(&id))
        };
        // The exit portal of the End is a respawn too, and the server's own spawn is in survival.
        let left_test_end = tracked
            && in_test_group(&config, &from)
            && from.ends_with("_the_end")
            && !world_in_group(&to, &config.world);
        // A bed or anchor inside the same group is fine.
        if (dead || left_test_end)
            && let Some((target, spot)) = respawn_spot(&config, &from)
            && !world_in_group(&to, &target)
            && let Some(world) = loaded_world(&server, &target, "minecraft:overworld")
                .or_else(|| server.get_world_by_name(&target))
        {
            event.new_world = world;
            event.position = spot_position(&spot);
            event.yaw = spot.yaw;
            event.pitch = spot.pitch;
            {
            let _ = event_ref.set(event);
            return;
        }
        }
        if !guard_test_world(&self.0, &config, &event.player, &from, &to).await {
            event.cancelled = true;
        }
        let _ = event_ref.set(event);
}
}

struct RespawnHandler(Arc<Shared>);

impl EventHandler<PlayerRespawnEvent> for RespawnHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerRespawnEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let id = event.player.get_id().to_string();
        self.0.state().dead.remove(&id);
        let config = self.0.config();
        let name = event.respawned_world.get_name();
        let uuid = event.player.get_id();
        let shared = Arc::clone(&self.0);
        // The client is still rebuilding its world; fix the state a tick later.
        schedule_delayed_task(2, move |server| async move {
            let Some(player) = server.get_player_by_uuid(uuid) else {
                return;
            };
            if world_in_group(&name, &config.world) {
                player.set_gamemode(GameMode::Adventure).await;
                set_flight(&shared, &player, config.double_jump.enabled && !is_op(&player));
                give_hub_items(&config, &player, false).await;
            } else if config.test_world.enabled && world_in_group(&name, &config.test_world.world) {
                player.set_gamemode(GameMode::Creative).await;
            }
        });
        let _ = event_ref.set(event);
}
}
