//! The Flamex network's lobby server and proxy, inside one Pumpkin server.
//!
//! The hub world stands in for the old Paper lobby (DeluxeHub and FlamexHub) and every other
//! world for the survival server. What the Velocity proxy did (FlamexHubCommand, SimpleReconnect)
//! happens here too: the `/hub` countdown, `/help`, `/discord`, the join and leave broadcasts and
//! sending a player back to the server they left from.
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
    events::{
        BlockBreakEvent, BlockPlaceEvent, EntityChangeBlockEvent, EntityDamageByEntityEvent,
        EntityDamageEvent, EntityPickupItemEvent, EventHandler, EventPriority, EventRef,
        FoodLevelChangeEvent, InventoryClickEvent, InventoryCloseEvent, PlayerChangeWorldEvent,
        PlayerChatEvent, PlayerCommandPreprocessEvent, PlayerDeathEvent, PlayerDropItemEvent,
        PlayerInteractEntityEvent, PlayerInteractEvent, PlayerJoinEvent, PlayerLeaveEvent,
        PlayerRespawnEvent, PlayerSwapHandsEvent, PlayerToggleFlightEvent, ServerTickEndEvent,
    },
    events_wit::InteractAction,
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

// FlamexHubCommand (proxy).
const DEFAULT_WHITE: u32 = 0xFF_FF_FF;
const DEFAULT_PURPLE: u32 = 0x8C_2D_C7;
const HELP_COMMAND_COLOR: u32 = 0x8C_2D_C7;
const HELP_YELLOW: u32 = 0xFF_FF_55;
const ERROR_RED: u32 = 0xFF_55_55;
const DISCORD_COLOR: u32 = 0x58_65_F2;
const DISCORD_URL: &str = "https://discord.gg/GqfTxZPGv4";
/// `network-styling.properties`: countdown.seconds.
const COUNTDOWN_SECONDS: u64 = 5;
/// `network-styling.properties`: combat.seconds.
const COMBAT_SECONDS: u64 = 10;
/// The proxy cancels the countdown once the squared distance moved exceeds this.
const MOVE_CANCEL_DISTANCE_SQ: f64 = 1.0E-4;

// FlamexHubPortal.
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
    /// Hub time of day (FlamexHub `seasonal.night-time`); the clock stands still there.
    time_of_day: u64,
    /// Keeps it snowing in the hub; the hub chunks need a snowy biome for the snow to show.
    snowfall: bool,
    globe: GlobeConfig,
    npcs: Vec<NpcConfig>,
    npc_look_range: f64,
    /// Permission-group order used for the rank line; the first group the player has wins.
    ranks: Vec<String>,
    /// Shown instead of the group name on the rank line.
    rank_names: HashMap<String, String>,
    /// Superflat world for staff, reached from the server selector.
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct TestWorldConfig {
    enabled: bool,
    /// World folder inside the server's world folder; its `world_gen_settings.dat` makes it flat.
    world: String,
    /// Roles (besides operators) that see the entry and may enter.
    ranks: Vec<String>,
    spawn: Spot,
    entry: SelectorEntry,
}

impl Default for TestWorldConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            world: "testworld".into(),
            ranks: vec!["owner".into(), "admin".into()],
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
                name: "&c&lTest World".into(),
                lore: vec![
                    "&7Superflat world to test builds and farms.".into(),
                    "&8Staff only. Click to teleport.".into(),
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
    /// FlamexHub's `globe_base_y`.
    base_y: f64,
    title_y_offset: f64,
    subtitle_y_offset: f64,
    click_y_offset: f64,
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
                name: "&a&lWelcome to the Flamex SMP".into(),
                lore: vec!["&7Right-click for server information and commands.".into()],
            },
            info_messages: vec![
                "&r".into(),
                "&a&lWelcome to the Flamex SMP".into(),
                "&r".into(),
                "&7Welcome to the Flamex SMP! Explore, meet the community, and enjoy your adventure."
                    .into(),
                "&r".into(),
                "&#8c2dc7/help &7- View all player commands".into(),
                "&r".into(),
                "&7Discord: &9&nhttps://discord.gg/GqfTxZPGv4".into(),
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
                name: "&dPlayers &8&l> &aShown &7(Right-Click)".into(),
                lore: vec!["&7Click to hide all players!".into()],
            },
            hider_hidden: HubItem {
                slot: 8,
                material: "minecraft:gray_dye".into(),
                name: "&dPlayers &8&l> &cHidden &7(Right-Click)".into(),
                lore: vec!["&7Click to show all players!".into()],
            },
            hider_cooldown_seconds: 3,
        }
    }
}

impl Default for SelectorConfig {
    fn default() -> Self {
        Self {
            title: "Flamex | Servers".into(),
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
            name: "&aFlamex SMP".into(),
            lore: vec![
                "&7Join the Flamex SMP survival world.".into(),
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
            title: "<gradient:#ff55ff:#aa00aa:#ff55ff:l>Flamex SMP</gradient> &7({online}/{max})"
                .into(),
            lines: vec![
                "&7&m              ".into(),
                "&e&lPlayer:".into(),
                "  &f{player}".into(),
                String::new(),
                "&e&lRank:".into(),
                "  &f{rank}".into(),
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
            prefix: "&dFlamex &8❙".into(),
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
                "rtp",
                "home",
                "homes",
                "sethome",
                "deletehome",
                "delhome",
                "tpr",
                "tpa",
                "tpdeny",
                "tpcancel",
            ]),
            time_of_day: 12_500,
            snowfall: true,
            test_world: TestWorldConfig::default(),
            extra_worlds: Vec::new(),
            globe: GlobeConfig::default(),
            npcs: default_npcs(),
            npc_look_range: 8.0,
            ranks: words(&["owner", "admin", "mod", "vip", "speler"]),
            rank_names: HashMap::from([("speler".to_string(), "default".to_string())]),
            messages: Messages::default(),
        }
    }
}

fn default_npcs() -> Vec<NpcConfig> {
    vec![
        NpcConfig {
            name: "xFlamexyy".into(),
            x: 5.577777717964484,
            y: 1.0,
            z: 9.510810684023792,
            yaw: 148.88568,
            pitch: 9.899998,
            skin_value: "ewogICJ0aW1lc3RhbXAiIDogMTc5NTIwMDk1MzE5MiwKICAicHJvZmlsZUlkIiA6ICJhYzRmNGQ4YjhiNWE0YTVjYmY2MjQ1NWRhYjFiYzgwNCIsCiAgInByb2ZpbGVOYW1lIiA6ICJ4RmxhbWV4eXkiLAogICJzaWduYXR1cmVSZXF1aXJlZCIgOiB0cnVlLAogICJ0ZXh0dXJlcyIgOiB7CiAgICAiU0tJTiIgOiB7CiAgICAgICJ1cmwiIDogImh0dHA6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1cmUvZmMyZDQxOWViZThkYmE0MTkzNjQ5MzkyYWUyNWQwZWQxMzZhOGU4ZmMxZGNhZTQ2ZjA5MDhhMjVkNDlmYzgzIiwKICAgICAgIm1ldGFkYXRhIiA6IHsKICAgICAgICAibW9kZWwiIDogInNsaW0iCiAgICAgIH0KICAgIH0KICB9Cn0=".into(),
            skin_signature: "ZYtsumdVnOJoq2oOISYGrXC6uk/gWflCoSYjfhxXbkFgCQNz27QI0Hvk7Oxo+In4zcTLe/7VCDCEoK01wN6MsoywF8GP4G5tzSoiaehRX35L+Cdy9OczitxIvwPuG4hONQF4h4Tc4aHFWhcE3QzoZucpIAjZii2xgnyBY9TDTwvQbVQV3vqFxQH4SGcAexg786N9XSt2u9YBZcZCEB1k0W7yh9Rt359Co4mi4dO1cN0bfT964ep27cSC1a60Gc7+Hmcfd9wvg4LAZs0pLxg92oSUji6Ke2mL53mlpHDej6Cz/tBd0ivKDkDPeTycS3mF9dNNpNx2YhPM8iIx7SpJmYh9Zg7yNCKXjMh3IWkh1JV6bop7wIWxcZiqs/9rYN6SnSDMzQjVGvuZj2X8nEEZuZWT9LOgkKSJxXn6gARj1jqPP61DiClNFwA5w9/3O2Lu/yKWGsWx/UlBg5yjWqTigCuwQktjdPJVNnSqng3XhY7FzIMQcn0HBnEmalrEj1jrs+3b0NFFvzUW6rIh/8jg2NUuJ/OJHqznZlynR6E0Mzu2H6AUokiuawGOH3GUEzT5IUpSb/ktUTu7RMieZJa5t1PZRo+s5WA4uiGJZEQLPtOQhsYqglcgVwuV3IjhVspdCfLwEJL/KS0KWh/Zxm3HnvhuHZwbrPUBuCjx5rEfZp0=".into(),
        },
        NpcConfig {
            name: "Jeff_Wilders".into(),
            x: -4.508816562025497,
            y: 1.0,
            z: 9.482918926972912,
            yaw: -149.46588,
            pitch: 10.499999,
            skin_value: "ewogICJ0aW1lc3RhbXAiIDogMTc5NDY4ODEwNTc3MCwKICAicHJvZmlsZUlkIiA6ICJhMTdlNTY0NGQ3MGE0ZmY4OWUxMDZhNTQ3NTliZTNkMiIsCiAgInByb2ZpbGVOYW1lIiA6ICJKZWZmX1dpbGRlcnMiLAogICJzaWduYXR1cmVSZXF1aXJlZCIgOiB0cnVlLAogICJ0ZXh0dXJlcyIgOiB7CiAgICAiU0tJTiIgOiB7CiAgICAgICJ1cmwiIDogImh0dHA6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1cmUvNDAwZGJhNzVhOGU2NzI4M2ZlYmIxNTM4YWEzYmQzNjkwNDA3MGU5NDkwZjNkNWQ1M2JhMzA4ZTc1YTA2Y2E4OCIKICAgIH0KICB9Cn0=".into(),
            skin_signature: "Y0SijAgJR/0IeD1VMcXk9gXawXVTdE2oOf4aNw6iUMUlrTR8s5kUcI6bd0hOU7JdoegVG0D3/VNg88i9qrO1AtxN2E4FJUikGW2XdMFmMcysz3tl5XzwPdBDvg9ejqSEk0bHDtatroA+tTrUFNPUz3KHWOhBfkR1sO+Ht0j7TSAUu95W9C/dnQdXYtWcarLPzEtlfKYkPYfSKcpVMIaV/NR4EoC2nRh0TSnqzmF+CveZRxsLwR4BMoPfNYvONLiKVKA90k1zRDjWmLRM23TeO8iW9B9Vi5rV9QGLv6L20xvCNdW2uBSZxnEkolkl24iacKU1BmtWiuTABTWH40F6uLjnvxO8K/11d6hrAFT0IupGohEkqNe8sAa9efQRmnUlOK/dJse1TOWxrMJRjoe5cHS8qrYkkTft9gdtHExX9RVIAL52a1Wwyig4ZxYEq72F0m3sgPZYLDfpX4mo/UPwagxl5NtSP9I+aDlzCWzDRmRJKY7NDUuXrLxjB7Nphcc8qD1pd1cn/QO3CgnUsrZ66k5SI8eu+4C8IIvcavQKjewnEdvGbDN9qbQIsSXtXmu2GcGsLrPgoLBA+k+2cAfb5akxfcxx2yADR4cv1EewaB4E3RXe6PE5p7xxTk0fGdvpAyrqLS2E7iqHCpfQNA5CWKbMdDqnl9TQBfYh2GxsSbU=".into(),
        },
    ]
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
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| {
        hex.chars()
            .fold("§x".to_string(), |code, c| format!("{code}§{c}"))
    })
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

async fn restore_slot(item: &Option<StoredItem>) -> Option<ItemStack> {
    match item {
        Some(item) => Some(restore_item(item).await),
        None => None,
    }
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

/// FlamexHubPortal's `experienceForLevel`: total experience at the start of a level.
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
    npcs_spawned: bool,
    npcs: Vec<Npc>,
    /// SimpleReconnect: the server each player was last on.
    last_server: HashMap<String, String>,
    /// Players the lobby server has seen, for DeluxeHub's first-join firework.
    hub_seen: HashSet<String>,
    /// Players who died and have not respawned yet.
    dead: HashSet<String>,
    /// Players whose inventory is being swapped. That waits on the server, and a second switch
    /// in the meantime would store or restore the same items again.
    switching: HashSet<String>,
}

/// Marks a player as switching until it is dropped.
struct SwitchLock<'a> {
    shared: &'a Shared,
    id: String,
}

impl Drop for SwitchLock<'_> {
    fn drop(&mut self) {
        self.shared.state().switching.remove(&self.id);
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

    /// `None` while this player is already switching.
    fn lock_switch(&self, id: &str) -> Option<SwitchLock<'_>> {
        let free = self.state().switching.insert(id.to_string());
        free.then(|| SwitchLock {
            shared: self,
            id: id.to_string(),
        })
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

    fn has_snapshot(&self, id: &str) -> bool {
        self.snapshot_path(id).exists()
    }

    fn write_snapshot(&self, id: &str, snapshot: &Snapshot) -> Result<(), String> {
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

/// The world by that name, created when the server does not have it yet.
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

fn can_use_test_world(config: &Config, player: &Player) -> bool {
    config.test_world.enabled
        && (is_op(player)
            || config.test_world.ranks.iter().any(|rank| {
                player.has_permission_set(&format!("pumpkin-roles:role.{rank}")) == Some(true)
            }))
}

/// From the lobby to the staff test world. The survival snapshot stays stored, so the
/// player counts as on the lobby side and `/hub` or the selector bring them back.
async fn enter_test_world(shared: &Shared, server: &Server, player: &Player) {
    let config = shared.config();
    let id = player.get_id().to_string();
    let Some(_switching) = shared.lock_switch(&id) else {
        return;
    };
    if !shared.has_snapshot(&id) {
        return;
    }
    let world = extra_overworld(server, &config.test_world.world).await;
    {
        let mut state = shared.state();
        let tick = state.tick;
        if let Some(entry) = state.hub.get_mut(&player.get_id().to_string()) {
            entry.entered_tick = tick;
        }
    }
    if let Some(mut snapshot) = shared.read_snapshot(&player.get_id().to_string())
        && snapshot.ender.is_none()
    {
        let saved = read_ender_chest(player).await.and_then(|ender| {
            snapshot.ender = Some(ender);
            shared.write_snapshot(&player.get_id().to_string(), &snapshot)
        });
        if let Err(reason) = saved {
            error!(%reason, "Could not save the ender chest; not entering the test world");
            return;
        }
        player.clear_ender_chest().await;
    }
    player.clear_effects();
    player.get_inventory().clear_all().await;
    set_flight(shared, player, false);
    player.set_gamemode(GameMode::Creative).await;
    let spawn = &config.test_world.spawn;
    player
        .teleport(
            spot_position(spawn),
            Some(spawn.yaw),
            Some(spawn.pitch),
            world,
        )
        .await;
    refresh_visibility(shared, server);
}

fn spot_position(spot: &Spot) -> Position {
    (spot.x, spot.y, spot.z)
}

fn is_op(player: &Player) -> bool {
    !matches!(player.get_permission_level(), PermissionLevel::Zero)
}

/// FlamexHubPortal's `canBuild` plus its creative check.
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
            description: "The Flamex lobby, proxy commands and server switching".into(),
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
        let state = State {
            last_server: read_json(&data_dir, "last_server.json"),
            hub_seen: read_json::<Vec<String>>(&data_dir, "hub_seen.json")
                .into_iter()
                .collect(),
            ..State::default()
        };
        let shared = Arc::new(Shared {
            data_dir,
            config: Mutex::new(config.clone()),
            state: Mutex::new(state),
        });

        let world = hub_world(&context.get_server(), &config).await;
        info!(world = %world.get_name(), "Hub world ready");

        let commands = [
            ("hub", "Return to the Hub", Destination::Hub),
            ("lobby", "Return to the Hub", Destination::Hub),
            ("survival", "Connect to Survival", Destination::Survival),
            ("discord", "Discord", Destination::Discord),
        ];
        for (label, description, destination) in commands {
            let node = format!("command.{label}");
            register_permission(&context, &node, description);
            let command = Command::new(&[label.to_string()], description).execute(HubCommand {
                shared: Arc::clone(&shared),
                label,
                destination,
            });
            context
                .register_command(command, format!("{PLUGIN_NAME}:{node}"))
                .await;
        }

        macro_rules! handler {
            ($handler:expr, $priority:expr, $blocking:expr) => {
                context.register_event_handler($handler, $priority, $blocking);
            };
        }
        handler!(
            TickHandler(Arc::clone(&shared)),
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
            DamageHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            PvpHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            FoodHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true
        );
        handler!(
            DropHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            TrampleHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            PickupHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true
        );
        handler!(
            SwapHandler(Arc::clone(&shared)),
            EventPriority::Normal,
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
            InteractHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            EntityInteractHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            BreakHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            PlaceHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            CommandHandlerEvent(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            ChatHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            FlightHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true
        );
        handler!(
            DeathHandler(Arc::clone(&shared)),
            EventPriority::Lowest,
            false
        );
        handler!(
            RespawnWorldHandler(Arc::clone(&shared)),
            EventPriority::Highest,
            true
        );
        handler!(
            RespawnHandler(Arc::clone(&shared)),
            EventPriority::Lowest,
            false
        );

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
    Discord,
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
            Destination::Discord => {
                sender.send_message(discord_message());
            }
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
                    if survival_group(&self.shared.config(), &player.get_world().get_name())
                        != MAIN_GROUP =>
                {
                    let id = player.get_id().to_string();
                    match take_snapshot(&player)
                        .await
                        .and_then(|snapshot| self.shared.write_snapshot(&id, &snapshot))
                    {
                        Ok(()) => {
                            connect_to_survival(&self.shared, &server, &player, Some(MAIN_GROUP))
                                .await
                        }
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

fn discord_message() -> TextComponent {
    TextComponent::text("Discord: ")
        .color_named(NamedColor::Gray)
        .add_child(
            colored(DISCORD_URL, DISCORD_COLOR)
                .underlined(true)
                .click_open_url(DISCORD_URL),
        )
}

fn send_help(player: &Player) {
    let line = |command: &str, description: &str| {
        colored(command, HELP_COMMAND_COLOR).add_child(
            TextComponent::text(&format!(" - {description}")).color_named(NamedColor::Gray),
        )
    };
    let lines = [
        TextComponent::text(" "),
        colored("---------------- [Help] ----------------", HELP_YELLOW),
        TextComponent::text(" "),
        line("/rtp", "Random teleport"),
        line("/sethome", "Set your home"),
        line("/home", "Teleport to your home"),
        line("/hub", "Return to the Hub"),
        TextComponent::text(""),
        line("/tpr <player>", "Send a teleport request"),
        line("/tpa", "Accept an incoming request"),
        line("/tpdeny", "Deny an incoming request"),
        line("/tpcancel", "Cancel your outgoing request"),
        colored("--------------------------------------", HELP_YELLOW),
        TextComponent::text(""),
    ];
    for line in lines {
        player.send_system_message(line, false);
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
    player.get_world().spawn_particle(
        Particle::Portal,
        (x, y + 1.0, z),
        (0.38, 0.8, 0.38),
        0.08,
        28,
    );
    player.play_sound(Sound::UiButtonClick, SoundCategory::Master, 0.7, 1.0);
    let unit = if seconds == 1 { "second" } else { "seconds" };
    player.show_actionbar(
        colored(&format!("Teleporting to {label} in "), DEFAULT_WHITE)
            .add_child(colored(&seconds.to_string(), DEFAULT_PURPLE))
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
        player.send_system_message(
            colored("Teleport cancelled because you moved.", ERROR_RED),
            false,
        );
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
                info!(
                    "Cancelling /hub countdown for {} after movement.",
                    player.get_name()
                );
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
async fn enter_hub(
    shared: &Shared,
    config: &Config,
    server: &Server,
    player: &Player,
    entry: HubEntry,
) -> bool {
    let id = player.get_id().to_string();
    let name = player.get_name();
    let Some(_switching) = shared.lock_switch(&id) else {
        return false;
    };
    if !shared.has_snapshot(&id) {
        let saved = take_snapshot(player)
            .await
            .and_then(|snapshot| shared.write_snapshot(&id, &snapshot));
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

    // Paper's join message, set by FlamexHubPortal.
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
    player
        .teleport(
            spot_position(&config.spawn),
            Some(config.spawn.yaw),
            Some(config.spawn.pitch),
            hub_world(server, config).await,
        )
        .await;
    update_experience(shared, server).await;
    refresh_visibility(shared, server);

    let uuid = player.get_id();
    // FlamexHubPortal: particles one tick after the spawn teleport, for the player alone.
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
    player.play_sound(
        Sound::EntityEndermanTeleport,
        SoundCategory::Master,
        1.0,
        1.0,
    );
    server
        .execute_command(
            format!("effect give {name} minecraft:resistance infinite 4 true"),
            ServerCommandSender::Console,
        )
        .await;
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
    server
        .execute_command(command, ServerCommandSender::Console)
        .await;
}

/// Sends a player from the lobby back to survival, where they were.
async fn connect_to_survival(
    shared: &Shared,
    server: &Server,
    player: &Player,
    target: Option<&str>,
) {
    let config = shared.config();
    let id = player.get_id().to_string();
    let Some(_switching) = shared.lock_switch(&id) else {
        return;
    };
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

    let gamemode = gamemode_from(&snapshot.gamemode);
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
        Some(world) => {
            player
                .teleport(
                    (destination.x, destination.y, destination.z),
                    Some(destination.yaw),
                    Some(destination.pitch),
                    world,
                )
                .await
        }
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
    player
        .set_experience_progress(snapshot.experience_progress)
        .await;
    player
        .set_experience_points(snapshot.experience_points)
        .await;
    for effect in &snapshot.effects {
        match restore_effect(effect) {
            Some(effect) => player.add_effect(effect).await,
            None => warn!(effect = %effect.effect, "Unknown stored effect"),
        }
    }
}

/// Restores the survival state of a player who left the hub world some other way (another
/// plugin, an admin teleport), where they are.
async fn restore_in_place(shared: &Shared, server: &Server, player: &Player) {
    let id = player.get_id().to_string();
    let Some(_switching) = shared.lock_switch(&id) else {
        return;
    };
    let Some(snapshot) = shared.read_snapshot(&id) else {
        return;
    };
    let entry = {
        let mut state = shared.state();
        let tick = state.tick;
        state.left.insert(id.clone(), tick);
        state.hub.remove(&id)
    };
    clear_sidebar(player, entry.as_ref());
    player.set_flying(false);
    player.set_allow_flight(false);
    player.set_gamemode(gamemode_from(&snapshot.gamemode)).await;
    player.clear_effects();
    apply_snapshot_items(player, &snapshot).await;
    restore_survival_stats(player, &snapshot).await;
    shared.retire_snapshot(&id);
    shared.set_last_server(&id, LAST_SERVER_SURVIVAL);
    refresh_visibility(shared, server);
}

// ---------------------------------------------------------------------------------------------
// Hub items
// ---------------------------------------------------------------------------------------------

async fn item(item: &HubItem, config: &Config) -> ItemStack {
    let stack = ItemStack::new(&item.material, 1);
    stack
        .set_custom_name(Some(config.text(&item.name).italic(false)))
        .await;
    stack
        .set_lore(
            item.lore
                .iter()
                .map(|line| config.text(line).italic(false))
                .collect(),
        )
        .await;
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
        player
            .set_inventory_item(hub_item.slot, Some(item(hub_item, config).await))
            .await;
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
        let found = match player.get_inventory_item(slot) {
            Some(stack) if stack.get_count().await > 0 => Some(item_id(&stack).await),
            _ => None,
        };
        let found = found.as_deref().filter(|id| *id != "minecraft:air");
        if expected.get(&slot).copied() != found {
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

/// FlamexHubPortal: the experience bar shows how many players are on the lobby.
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

fn rank(config: &Config, player: &Player) -> String {
    let group = config
        .ranks
        .iter()
        .find(|group| {
            player.has_permission_set(&format!("pumpkin-roles:role.{group}")) == Some(true)
        })
        .cloned()
        .unwrap_or_else(|| "default".into());
    config.rank_names.get(&group).cloned().unwrap_or(group)
}

fn update_sidebar(shared: &Shared, config: &Config, hub_count: usize, player: &Player) {
    if !config.sidebar.enabled {
        return;
    }
    let fill = |text: &str| {
        text.replace("{player}", &player.get_name())
            .replace("{rank}", &rank(config, player))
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
        scoreboard.add_objective(
            SIDEBAR,
            title,
            RenderType::Integer,
            Some(NumberFormat::Blank),
        );
        scoreboard.set_display_slot(DisplaySlot::Sidebar, SIDEBAR);
    } else {
        scoreboard.update_objective(
            SIDEBAR,
            title,
            RenderType::Integer,
            Some(NumberFormat::Blank),
        );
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
        if let Some(world) = &world {
            let globe_loaded = tick_globe(&config, world, tick).await;
            // The NPCs stand next to the globe, so they go up once its chunk is loaded.
            if globe_loaded && !self.0.state().npcs_spawned {
                spawn_npcs(&self.0, &config, &server, world).await;
            }
            tick_npcs(&self.0, &config, &server).await;
            clear_hostile_mobs(world);
            // FlamexHubPortal's seasonal lock: pinned every tick, so the hub clock never moves.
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
        let hub_count = players_on(&self.0, &server, true, None).len();
        for player in &server.get_all_players() {
            tick_player(&self.0, &config, &server, player, tick, hub_count).await;
        }
    }
}

/// Compares with a namespaced id; `get_block` leaves out the `minecraft:` namespace.
fn is_block(world: &World, pos: BlockPos, id: &str) -> bool {
    let name = world.get_block(pos).name;
    name == id || id.strip_prefix("minecraft:") == Some(name.as_str())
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
    let (tracked, entered_tick, busy, left_tick, countdown) = {
        let state = shared.state();
        let entry = state.hub.get(&id);
        (
            entry.is_some(),
            entry.map_or(0, |entry| entry.entered_tick),
            state.joining.contains(&id) || state.switching.contains(&id),
            state.left.get(&id).copied(),
            state.countdowns.contains_key(&id),
        )
    };
    if busy || left_tick.is_some_and(|left| tick.saturating_sub(left) <= TELEPORT_GRACE_TICKS) {
        return;
    }
    let settled = tick.saturating_sub(entered_tick) > TELEPORT_GRACE_TICKS;
    if tracked && !in_world && settled && !in_test_world(player, config) {
        info!(player = %player.get_name(), "Left the hub world without /survival; restoring");
        restore_in_place(shared, server, player).await;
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
        player
            .teleport(
                spot_position(&config.lobby_spawn),
                Some(config.lobby_spawn.yaw),
                Some(config.lobby_spawn.pitch),
                player.get_world(),
            )
            .await;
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
        && matches!(
            player.get_gamemode(),
            GameMode::Adventure | GameMode::Survival
        )
        && !is_op(player);
    let launchpad_ready = config.launchpad.enabled && tick >= entry.launch_ready_tick;
    drop(state);
    if jump_player && moved_vertically && !flight_allowed && world.get_block(below).is_solid {
        set_flight(shared, player, true);
    }

    if launchpad_ready
        && is_block(&world, feet, &config.launchpad.plate)
        && is_block(&world, below, &config.launchpad.base)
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
                    || tick
                        .saturating_sub(entry.sidebar_from_tick)
                        .is_multiple_of(config.sidebar.refresh_ticks))
        })
    };
    if sidebar_due {
        update_sidebar(shared, config, hub_count, player);
    }
}

/// The old hub ran on Peaceful. Difficulty is shared between worlds here, so every tick the hub
/// drops the mobs vanilla's `Mob.checkDespawn` discards on Peaceful (`allowed_in_peaceful: false`).
fn clear_hostile_mobs(world: &World) {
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
    if !announcements.enabled
        || announcements.messages.is_empty()
        || tick < ANNOUNCEMENT_FIRST_DELAY_TICKS
    {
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

/// FlamexHubPortal's globe: it bobs and turns, and its labels and click box follow it.
async fn tick_globe(config: &Config, world: &World, tick: u64) -> bool {
    let globe = &config.globe;
    let mut item = None;
    let mut others = Vec::new();
    for entity in world.get_entities() {
        let uuid = entity.get_uuid().to_string();
        if uuid == globe.item {
            item = Some(entity);
        } else if uuid == globe.title {
            others.push((entity, globe.title_y_offset));
        } else if uuid == globe.subtitle {
            others.push((entity, globe.subtitle_y_offset));
        } else if uuid == globe.interaction {
            others.push((entity, globe.click_y_offset));
        }
    }
    let Some(item) = item else {
        return false;
    };
    let (x, _, z) = item.get_position();
    let y = globe.base_y + (tick as f64 * 0.05).sin() * 0.2;
    let yaw = item.get_yaw() + 2.0;
    item.teleport((x, y, z), item.get_world()).await;
    item.set_rotation(yaw, item.get_pitch());
    for (entity, offset) in others {
        entity
            .teleport((x, y + offset, z), entity.get_world())
            .await;
        entity.set_rotation(yaw, entity.get_pitch());
    }
    true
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
        server
            .execute_command(command, ServerCommandSender::Console)
            .await;
    }
    let mut npcs = Vec::new();
    for npc in &config.npcs {
        let found = world.get_entities().into_iter().find(|entity| {
            let (x, y, z) = entity.get_position();
            entity.get_type() == EntityType::Mannequin
                && (x - npc.x).abs() < 0.01
                && (y - npc.y).abs() < 0.01
                && (z - npc.z).abs() < 0.01
        });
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
    for (
        index,
        Npc {
            entity_id,
            eye,
            head,
        },
    ) in npcs.into_iter().enumerate()
    {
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
        let body = config.npcs.get(index).map_or(0, |npc| angle_byte(npc.yaw));
        for viewer in &viewers {
            if let Some(java) = viewer.as_java() {
                java.send_packet(ClientboundPacket::CHeadRot(CHeadRot {
                    entity_id,
                    head_yaw: new_head.0,
                }))
                .await;
                java.send_packet(ClientboundPacket::CUpdateEntityRot(CUpdateEntityRot {
                    entity_id,
                    yaw: body,
                    pitch: new_head.1,
                    on_ground: true,
                }))
                .await;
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
        {
            let mut state = shared.state();
            let tick = state.tick;
            let entry = state.hub.entry(id.clone()).or_default();
            entry.entered_tick = tick;
            entry.sidebar_from_tick = tick + config.sidebar.join_delay_ticks;
            entry.sidebar_lines.clear();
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
        }
        let _ = event_ref.set(event);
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
        if let Some(victim) = victim
            .as_ref()
            .filter(|player| in_hub_world(player, &config))
        {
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
            let by_mob =
                attacker.is_some()
                    || victim.get_world().get_entities().iter().any(|entity| {
                        entity.get_id() as i32 == event.damager_id && entity.is_mob()
                    });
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
        }
        let _ = event_ref.set(event);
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
        }
        let _ = event_ref.set(event);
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
fn unknown_command(command: &str) -> [TextComponent; 2] {
    [
        TextComponent::translate("command.unknown.command", vec![]).color_named(NamedColor::Red),
        TextComponent::text("")
            .color_named(NamedColor::Red)
            .add_child(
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
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerCommandPreprocessEvent>) {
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
        // The proxy answers `/help` before any server sees it.
        if root == "help" {
            event.cancelled = true;
            send_help(&event.player);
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
            return;
        }
        let message = event.message.trim().to_string();
        let lower = message.to_lowercase();
        if !config
            .blocked_words
            .iter()
            .any(|word| lower.contains(&word.to_lowercase()))
        {
            return;
        }
        // DeluxeHub's anti-swear.
        event.cancelled = true;
        player.send_system_message(config.text(&config.messages.anti_swear_blocked), false);
        let notice = config
            .messages
            .anti_swear_notify
            .replace("{player}", &player.get_name())
            .replace("{word}", &message);
        for admin in players_on(&self.0, &server, true, None)
            .iter()
            .filter(|other| is_op(other))
        {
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
            || !matches!(
                player.get_gamemode(),
                GameMode::Adventure | GameMode::Survival
            )
        {
            return;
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
            return;
        }
        let config = self.0.config();
        let player = &event.player;
        if !in_hub_world(player, &config) {
            return;
        }
        // FlamexHubPortal: nothing to use in the hub unless building, but the globe can be clicked.
        let aiming_at_globe = player
            .as_entity()
            .get_target_entity(6.0)
            .is_some_and(|entity| entity.get_uuid().to_string() == config.globe.interaction);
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
            return;
        }
        let entity = player
            .get_world()
            .get_entities()
            .into_iter()
            .find(|entity| entity.get_id() as i32 == event.entity_id);
        let Some(uuid) = entity.map(|entity| entity.get_uuid().to_string()) else {
            return;
        };
        let globe = &config.globe;
        if uuid == globe.title || uuid == globe.subtitle {
            event.cancelled = true;
        } else if uuid == globe.interaction {
            event.cancelled = true;
            let id = player.get_id().to_string();
            let ready = {
                let mut state = self.0.state();
                let tick = state.tick;
                if state
                    .portal_ready
                    .get(&id)
                    .is_some_and(|&ready| ready > tick)
                {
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
                        connect_to_survival(&shared, &server, &player, None).await;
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
                config.text(
                    &config
                        .messages
                        .cooldown
                        .replace("{time}", &left.to_string()),
                ),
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
    player
        .set_inventory_item(hider.slot, Some(item(hider, config).await))
        .await;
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
            Some(entry) => {
                item(
                    &HubItem {
                        slot: 0,
                        material: entry.material.clone(),
                        name: entry.name.clone(),
                        lore: entry.lore.clone(),
                    },
                    config,
                )
                .await
            }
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
        let is_entry = slot.is_some_and(|slot| {
            config
                .selector
                .entries
                .iter()
                .any(|entry| entry.slot == slot)
        });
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
    }
}

/// Where a player who died in `world` respawns when there is no bed: inside the same group, so
/// the hub, the test world and the extra worlds never throw a dead player into another
/// inventory's world.
fn respawn_spot(config: &Config, world: &str) -> Option<(String, Spot)> {
    if world_in_group(world, &config.world) {
        return Some((config.world.clone(), config.spawn.clone()));
    }
    if config.test_world.enabled && world_in_group(world, &config.test_world.world) {
        return Some((
            config.test_world.world.clone(),
            config.test_world.spawn.clone(),
        ));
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
        if !self
            .0
            .state()
            .dead
            .contains(&event.player.get_id().to_string())
        {
            return;
        }
        let config = self.0.config();
        let died_in = event.previous_world.get_name();
        let Some((target, spot)) = respawn_spot(&config, &died_in) else {
            return;
        };
        // A bed or anchor inside the same group is fine.
        if world_in_group(&event.new_world.get_name(), &target) {
            return;
        }
        let Some(world) = loaded_world(&server, &target, "minecraft:overworld")
            .or_else(|| server.get_world_by_name(&target))
        else {
            return;
        };
        event.new_world = world;
        event.position = spot_position(&spot);
        event.yaw = spot.yaw;
        event.pitch = spot.pitch;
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
                set_flight(
                    &shared,
                    &player,
                    config.double_jump.enabled && !is_op(&player),
                );
                give_hub_items(&config, &player, false).await;
            } else if config.test_world.enabled && world_in_group(&name, &config.test_world.world) {
                player.set_gamemode(GameMode::Creative).await;
            }
        });
    }
}
