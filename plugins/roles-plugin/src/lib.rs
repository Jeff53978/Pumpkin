//! Roles with their own permissions, chat prefix, nametag prefix and tab list entry.
//!
//! Every player has one role (the default role unless an operator assigned another). A role
//! grants permission nodes (also those of the roles it inherits), decorates the player's chat
//! messages, puts a prefix above their head through a scoreboard team and sets their tab list
//! name and position. The tab list header and footer are configurable. Only operators can
//! create, edit and assign roles.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use pumpkin_plugin_api::{
    CollisionRule, Context, NametagVisibility, Plugin, PluginMetadata, Server, TeamSettings,
    command::{
        Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, CommandSuggestion,
        CommandSuggestions, ConsumedArgs, StringType, SuggestionRequest,
    },
    command_wit::PermissionLevel,
    commands::{CommandHandler, CommandSuggestionHandler},
    common::NamedColor,
    events::{
        EventHandler, EventPriority, EventRef, PlayerChatEvent, PlayerJoinEvent, PlayerLeaveEvent,
        ServerTickEndEvent,
    },
    permission,
    player::Player,
    text::TextComponent,
    wit::pumpkin::plugin::player::PlayerSkin,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

mod layout;

const PLUGIN_NAME: &str = "pumpkin-roles";
/// TAB's `default-refresh-interval` of 500 ms.
const LAYOUT_REFRESH_TICKS: u64 = 10;
/// TAB's skin cache entry for `mineskin:37e93c8e12cd426cb28fce31969e0674`.
const LAYOUT_DEFAULT_SKIN_VALUE: &str = "ewogICJ0aW1lc3RhbXAiIDogMTY0NDcwNTExNjQ2OCwKICAicHJvZmlsZUlkIiA6ICJmZDQ3Y2I4YjgzNjQ0YmY3YWIyYmUxODZkYjI1ZmMwZCIsCiAgInByb2ZpbGVOYW1lIiA6ICJDVUNGTDEyIiwKICAic2lnbmF0dXJlUmVxdWlyZWQiIDogdHJ1ZSwKICAidGV4dHVyZXMiIDogewogICAgIlNLSU4iIDogewogICAgICAidXJsIiA6ICJodHRwOi8vdGV4dHVyZXMubWluZWNyYWZ0Lm5ldC90ZXh0dXJlL2ZmOWJiOWU1NjEyNWM4MjI3Yjk0YmJkYTlmNmUwZjg2MjkzMWMyMjkyNTViYThmMTIwNWQxM2M0NGMxYmI1NjEiCiAgICB9CiAgfQp9";
const LAYOUT_DEFAULT_SKIN_SIGNATURE: &str = "D24yzbg+aBETxe5e+acQR8xJwBkhf8+CdkNYi1ufu3NgXk6YK67dIij8o3QtMx/y3rR6xupRq7bKHUGGgkw+joCC/mtG6yDdLbD32s//VAhA+VVDbIQq/CJrJ8oYarerElTjOF08zxQCw8n97cfI10gkoZvdTDouRfTfQYIIo6vvG9kTGyAJv7mIriTvxE/nwP3m6WlwRmtKWOqDhiMRNoWwo9btCp5JTZR9HVFaZdsNQvh6gUmjBqHoKtr/xWOVveEhQ5mc8WZh0dAiiC3Astfr0VIx7HW1+xNu+Z7xvRMgbZ+SbKuRwotW2KHCN+BDymTbiQ3GBljjXDjwFao0sBHQ24DjafWQcuEEWNsDnhDHtmG3tKdvGQbZ1bYhh97EjRYKXG+eZKMrFGG4jr9oCg0JD3JMBc88Z0mJWyKzPF9B+klFocmrFBF/UgkQnzkNShfkpC6RjUfCymrnAFAoV6XBcznbKQzyKKAMeNE3LPFZ3iS2Tygbrqo2Sjmq9zGpjva04RxWHJ1oeKzROQkge0z96AOO7ChTFTXqnNnAjdkfW2TjK7pSIwS0vMGsUgm1C/amzMpZdJuI0FXFEzz1jhFi5cdwHXSQY1gVpa4VTLNQvu1xgcnbOVJaV0Ty+AebI2s6CLt6OcpI3QKY+KPlITuwj5HydMiQvfYldhiHPjc=";
/// Ticks after joining at which the nametag team is sent again.
const NAMETAG_RESEND_DELAYS: [u64; 3] = [10, 40, 120];
const TEAM_PREFIX: &str = "role_";
const MAX_ROLE_NAME_LENGTH: usize = 16;

// ---------------------------------------------------------------------------------------------
// Config and data
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    /// Chat line. Placeholders: {prefix} {name_color} {name} {chat_color} {message} {role}.
    chat_format: String,
    /// Tab list entry. Placeholders: {tab_prefix} {name_color} {name} {role}.
    tab_name_format: String,
    /// The old proxy's TAB layout: fake tab entries in a fixed grid.
    layout: LayoutConfig,
    /// Tab list header and footer; `\n` starts a new line. Placeholders: {player} {role}
    /// {online} {max} {ping} {tps} {mspt}.
    tab_header: String,
    tab_footer: String,
    /// How often the header and footer refresh, in ticks.
    tab_update_ticks: u64,
    /// Players with this permission may use `&` colour codes in chat.
    chat_color_permission: String,
    /// Chat prefix of messages from this plugin.
    message_prefix: String,
    /// World of the hub. Chat stays on its own side, hub or survival, like the old per-server chat.
    hub_world: String,
    /// Resource pack characters usable as `:name:` in every prefix and format.
    glyphs: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            chat_format: "{prefix}{name_color}{name}&8 » {chat_color}{message}".into(),
            tab_name_format: "{tab_prefix}{name_color}{name}".into(),
            tab_header: "\n&5&l✦ &d&lSERVER &5&l✦\n&7Welkom, &d{player}&7!\n".into(),
            tab_footer:
                "\n&7Online: &d{online}&8/&d{max} &8| &7Ping: &d{ping}ms &8| &7TPS: &d{tps}\n"
                    .into(),
            tab_update_ticks: 20,
            layout: LayoutConfig::default(),
            chat_color_permission: format!("{PLUGIN_NAME}:chat.color"),
            message_prefix: "&5&l✦ &dRollen &8» &7".into(),
            hub_world: "hub".into(),
            // The OWNER and ADMIN badges of the Flamex SMP panels pack.
            glyphs: BTreeMap::from([
                ("owner".into(), "\u{E004}".into()),
                ("admin".into(), "\u{E005}".into()),
            ]),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct LayoutConfig {
    enabled: bool,
    /// TAB's `GROUPS` sorting; roles not listed come after these, then names A to Z.
    sort_roles: Vec<String>,
    /// The `default-skin` empty slots show (TAB's cached `mineskin:37e93c8e12cd426cb28fce31969e0674`).
    default_skin_value: String,
    default_skin_signature: String,
    empty_slot_ping: i32,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            // The proxy sorted LuckPerms groups owner, admin, default.
            sort_roles: vec!["owner".into(), "admin".into(), "speler".into()],
            default_skin_value: LAYOUT_DEFAULT_SKIN_VALUE.into(),
            default_skin_signature: LAYOUT_DEFAULT_SKIN_SIGNATURE.into(),
            empty_slot_ping: 0,
        }
    }
}

impl Config {
    fn message(&self, text: &str) -> TextComponent {
        legacy(&format!("{}{text}", self.message_prefix))
    }

    /// Replaces `:name:` glyph placeholders and `\uXXXX` escapes, so resource pack characters
    /// can be typed in commands.
    fn expand(&self, text: &str) -> String {
        let mut text = text.to_string();
        for (name, glyph) in &self.glyphs {
            text = text.replace(&format!(":{name}:"), glyph);
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(index) = rest.find("\\u") {
            out.push_str(&rest[..index]);
            let escape = &rest[index + 2..];
            match escape
                .get(..4)
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .and_then(char::from_u32)
            {
                Some(c) => {
                    out.push(c);
                    rest = &escape[4..];
                }
                None => {
                    out.push_str("\\u");
                    rest = escape;
                }
            }
        }
        out.push_str(rest);
        out
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Role {
    /// Shown in front of the name in chat.
    chat_prefix: String,
    /// Font of the chat prefix, for resource packs with a separate chat font (`flamex:chat`).
    chat_prefix_font: Option<String>,
    /// Shown above the player's head (scoreboard team prefix).
    nametag_prefix: String,
    /// Shown in front of the name in the tab list; the chat prefix when not set.
    tab_prefix: Option<String>,
    /// Colour code of the name, e.g. `&d`.
    name_color: String,
    /// Colour code of the chat message.
    chat_color: String,
    /// Higher weights come first in the tab list.
    weight: i32,
    /// Permission nodes; a leading `-` denies the node.
    permissions: Vec<String>,
    /// Roles whose permissions this role also gets.
    inherits: Vec<String>,
}

impl Default for Role {
    fn default() -> Self {
        Self {
            chat_prefix: "&7".into(),
            chat_prefix_font: None,
            nametag_prefix: "&7".into(),
            tab_prefix: None,
            name_color: "&7".into(),
            chat_color: "&f".into(),
            weight: 0,
            permissions: vec![],
            inherits: vec![],
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Assignment {
    /// Last known name, for listing offline players.
    name: String,
    role: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Data {
    default_role: String,
    roles: BTreeMap<String, Role>,
    /// Role per player uuid.
    players: BTreeMap<String, Assignment>,
}

impl Default for Data {
    fn default() -> Self {
        let role =
            |chat: &str, nametag: &str, name_color: &str, weight: i32, inherits: &[&str]| Role {
                chat_prefix: chat.into(),
                chat_prefix_font: None,
                nametag_prefix: nametag.into(),
                tab_prefix: None,
                name_color: name_color.into(),
                chat_color: "&f".into(),
                weight,
                permissions: vec![],
                inherits: inherits.iter().map(|r| (*r).to_string()).collect(),
            };
        let mut roles = BTreeMap::new();
        roles.insert("speler".into(), role("&8[&7Speler&8] ", "&7", "&7", 0, &[]));
        roles.insert(
            "vip".into(),
            role("&8[&dVIP&8] ", "&d[VIP] ", "&d", 10, &["speler"]),
        );
        roles.insert(
            "mod".into(),
            role("&8[&5Mod&8] ", "&5[Mod] ", "&5", 50, &["vip"]),
        );
        // White, so the badge images keep their own colours.
        let badge = |glyph: &str, name_color: &str, weight: i32, inherits: &[&str]| Role {
            chat_prefix_font: Some("flamex:chat".into()),
            ..role(
                &format!("&f:{glyph}: "),
                &format!("&f:{glyph}: "),
                name_color,
                weight,
                inherits,
            )
        };
        roles.insert("admin".into(), badge("admin", "&d", 100, &["mod"]));
        roles.insert("owner".into(), badge("owner", "&5", 1000, &["admin"]));
        Self {
            default_role: "speler".into(),
            roles,
            players: BTreeMap::new(),
        }
    }
}

impl Data {
    /// The role of a player; `sanitized` makes sure the default role exists.
    fn role_of(&self, id: &str) -> (String, Role) {
        let name = self
            .players
            .get(id)
            .map(|assignment| assignment.role.as_str())
            .filter(|role| self.roles.contains_key(*role))
            .unwrap_or(&self.default_role);
        (
            name.to_string(),
            self.roles.get(name).cloned().unwrap_or_default(),
        )
    }

    /// Nodes granted (`true`) or denied (`false`), own nodes overriding inherited ones.
    fn permissions(&self, role: &str) -> BTreeMap<String, bool> {
        let mut order = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![role.to_string()];
        // Depth first through the inheritance, ancestors applied before descendants.
        while let Some(name) = stack.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(role) = self.roles.get(&name) {
                order.push(name.clone());
                stack.extend(role.inherits.iter().cloned());
            }
        }
        let mut nodes = BTreeMap::new();
        for name in order.iter().rev() {
            for node in &self.roles[name].permissions {
                match node.strip_prefix('-') {
                    Some(node) => nodes.insert(node.to_string(), false),
                    None => nodes.insert(node.clone(), true),
                };
            }
        }
        nodes
    }

    fn sanitized(mut self) -> Self {
        if self.roles.is_empty() {
            self.roles = Self::default().roles;
        }
        if !self.roles.contains_key(&self.default_role) {
            self.default_role = self.roles.keys().next().cloned().unwrap_or_default();
        }
        self
    }
}

fn legacy(text: &str) -> TextComponent {
    TextComponent::from_legacy_string(&text.replace('&', "§"))
}

fn named_color(code: &str) -> NamedColor {
    match code.trim_start_matches(['&', '§']).chars().next() {
        Some('0') => NamedColor::Black,
        Some('1') => NamedColor::DarkBlue,
        Some('2') => NamedColor::DarkGreen,
        Some('3') => NamedColor::DarkAqua,
        Some('4') => NamedColor::DarkRed,
        Some('5') => NamedColor::DarkPurple,
        Some('6') => NamedColor::Gold,
        Some('7') => NamedColor::Gray,
        Some('8') => NamedColor::DarkGray,
        Some('9') => NamedColor::Blue,
        Some('a') => NamedColor::Green,
        Some('b') => NamedColor::Aqua,
        Some('c') => NamedColor::Red,
        Some('d') => NamedColor::LightPurple,
        Some('e') => NamedColor::Yellow,
        _ => NamedColor::White,
    }
}

fn read_json<T: for<'de> Deserialize<'de> + Default + Serialize>(path: &Path, what: &str) -> T {
    let value = match fs::read_to_string(path) {
        Ok(contents) => match serde_json::from_str(&contents) {
            Ok(value) => value,
            Err(error) => {
                // Keep the broken file so nothing is lost; run on defaults.
                warn!(path = %path.display(), %error, "Invalid {what}; using defaults");
                return T::default();
            }
        },
        Err(_) => T::default(),
    };
    write_json(path, &value);
    value
}

fn write_json<T: Serialize>(path: &Path, value: &T) {
    match serde_json::to_string_pretty(value) {
        Ok(contents) => {
            if let Err(error) = fs::write(path, contents) {
                warn!(path = %path.display(), %error, "Could not save");
            }
        }
        Err(error) => warn!(%error, "Could not serialize"),
    }
}

// ---------------------------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------------------------

struct State {
    config: Config,
    data: Data,
    /// Nodes this plugin set on each online player, to undo them on a role change.
    applied: HashMap<String, Vec<String>>,
    tick: u64,
    layouts: layout::Layouts,
    /// Players whose nametag team is sent again at the given tick after they joined.
    pending_nametags: HashMap<String, Vec<u64>>,
}

struct Shared {
    data_dir: PathBuf,
    state: Mutex<State>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn save(&self, state: &State) {
        write_json(&self.data_dir.join("roles.json"), &state.data);
    }

    fn load(&self) {
        let config: Config = read_json(&self.data_dir.join("config.json"), "roles config");
        let data: Data = read_json::<Data>(&self.data_dir.join("roles.json"), "roles").sanitized();
        let mut state = self.state();
        state.config = config;
        state.data = data;
    }
}

fn team_name(role: &str) -> String {
    format!("{TEAM_PREFIX}{role}")
}

/// Creates or updates the scoreboard team of every role in every world.
fn sync_teams(server: &Server, config: &Config, data: &Data) {
    for world in server.get_all_worlds() {
        let scoreboard = world.get_scoreboard();
        let existing: HashSet<String> = scoreboard.get_teams().into_iter().collect();
        for (name, role) in &data.roles {
            let team = team_name(name);
            let settings = TeamSettings {
                display_name: TextComponent::text(name),
                friendly_fire: true,
                see_friendly_invisibles: false,
                nametag_visibility: NametagVisibility::Always,
                collision_rule: CollisionRule::Always,
                color: named_color(&role.name_color),
                prefix: legacy(&config.expand(&role.nametag_prefix)),
                suffix: TextComponent::text(""),
            };
            if existing.contains(&team) {
                scoreboard.update_team(&team, settings);
            } else {
                scoreboard.create_team(&team, settings);
            }
        }
        // Teams of deleted roles.
        for team in existing {
            if let Some(role) = team.strip_prefix(TEAM_PREFIX)
                && !data.roles.contains_key(role)
            {
                scoreboard.remove_team(&team);
            }
        }
    }
}

/// Applies the role of one online player: permissions, nametag team and tab entry.
fn apply(server: &Server, state: &mut State, player: &Player) {
    let id = player.get_id().to_string();
    let name = player.get_name();
    let (role_name, role) = state.data.role_of(&id);

    for node in state.applied.remove(&id).unwrap_or_default() {
        player.unset_permission(&node);
    }
    let mut nodes = state.data.permissions(&role_name);
    // Lets other plugins (the hub sidebar) see the role.
    nodes.insert(format!("{PLUGIN_NAME}:role.{role_name}"), true);
    for (node, value) in &nodes {
        player.set_permission(node, *value);
    }
    state
        .applied
        .insert(id.clone(), nodes.into_keys().collect());

    if let Some(assignment) = state.data.players.get_mut(&id) {
        assignment.name.clone_from(&name);
    }

    let team = team_name(&role_name);
    for world in server.get_all_worlds() {
        let scoreboard = world.get_scoreboard();
        // Always resend: a joining client may not have processed the team packets yet.
        scoreboard.add_player_to_team(&team, &name);
    }

    player.set_tab_list_name(Some(legacy(&tab_name(state, &id, &name))));
    player.set_tab_list_order(role.weight);
    // TAB's layout hides the real entries (`hideAllPlayers`); the fake slots show everyone.
    player.set_tab_list_listed(!state.config.layout.enabled);
}

/// The tab list text of a player, as legacy text with `&` codes.
fn tab_name(state: &State, id: &str, name: &str) -> String {
    let (role_name, role) = state.data.role_of(id);
    let tab_name = state
        .config
        .tab_name_format
        .replace(
            "{tab_prefix}",
            role.tab_prefix.as_deref().unwrap_or(&role.chat_prefix),
        )
        .replace("{name_color}", &role.name_color)
        .replace("{name}", name)
        .replace("{role}", &role_name);
    state.config.expand(&tab_name)
}

/// TAB's layout refresh: every online player in `GROUPS` then `PLACEHOLDER_A_TO_Z:%player%`
/// order (case-sensitive), shown to every Java player.
fn refresh_layout(server: &Server, state: &mut State) {
    let layout = &state.config.layout;
    if !layout.enabled {
        state.layouts.clear(server);
        return;
    }
    let mut players: Vec<(String, layout::SlotPlayer)> = server
        .get_all_players()
        .iter()
        .map(|player| {
            let id = player.get_id().to_string();
            let name = player.get_name();
            let (role_name, _) = state.data.role_of(&id);
            // Groups.getChars: the 1-based position in the list, or one past it, as a char.
            let position = layout
                .sort_roles
                .iter()
                .position(|role| role.eq_ignore_ascii_case(&role_name))
                .unwrap_or(layout.sort_roles.len())
                + 1;
            let group_char = char::from_u32(position as u32 + 47).unwrap_or('~');
            let slot = layout::SlotPlayer {
                display: tab_name(state, &id, &name),
                skin: player.get_skin(),
                ping: i32::try_from(player.get_ping()).unwrap_or(i32::MAX),
                id,
            };
            (format!("{group_char}{name}"), slot)
        })
        .collect();
    players.sort_by(|(a, _), (b, _)| a.cmp(b));
    let players: Vec<layout::SlotPlayer> = players.into_iter().map(|(_, slot)| slot).collect();
    let default_skin = PlayerSkin {
        value: layout.default_skin_value.clone(),
        signature: Some(layout.default_skin_signature.clone()),
    };
    let empty_slot_ping = layout.empty_slot_ping;
    state
        .layouts
        .refresh(server, &players, &default_skin, empty_slot_ping);
}

fn apply_all(server: &Server, shared: &Shared) {
    let mut state = shared.state();
    sync_teams(server, &state.config, &state.data);
    for player in server.get_all_players() {
        apply(server, &mut state, &player);
    }
}

// ---------------------------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------------------------

struct RolesPlugin;

impl Plugin for RolesPlugin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: PLUGIN_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "Roles, permissions, chat prefixes, nametags and tab list".into(),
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
        let shared = Arc::new(Shared {
            data_dir,
            state: Mutex::new(State {
                config: Config::default(),
                data: Data::default(),
                applied: HashMap::new(),
                tick: 0,
                layouts: layout::Layouts::default(),
                pending_nametags: HashMap::new(),
            }),
        });
        shared.load();

        let color = permission::Permission {
            node: format!("{PLUGIN_NAME}:chat.color"),
            description: "Use & colour codes in chat".into(),
            default: permission::PermissionDefault::Op(permission::PermissionLevel::Two),
            children: vec![],
        };
        if let Err(error) = context.register_permission(&color) {
            warn!(%error, "Could not register the chat colour permission");
        }

        context.register_event_handler(
            JoinHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        context.register_event_handler(
            LeaveHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        context.register_event_handler(
            ChatHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            true,
        );
        context.register_event_handler(
            TabHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        register_commands(&context, &shared).await;
        apply_all(&context.get_server(), &shared);
        info!("Roles loaded");
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        Ok(())
    }
}

struct JoinHandler(Arc<Shared>);

impl EventHandler<PlayerJoinEvent> for JoinHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerJoinEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let mut state = self.0.state();
        sync_teams(&server, &state.config, &state.data);
        apply(&server, &mut state, &event.player);
        update_tab(&server, &state, &event.player);
        let tick = state.tick;
        state.pending_nametags.insert(
            event.player.get_id().to_string(),
            NAMETAG_RESEND_DELAYS
                .iter()
                .map(|delay| tick + delay)
                .collect(),
        );
    }
}

struct LeaveHandler(Arc<Shared>);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let id = event.player.get_id().to_string();
        let nodes = {
            let mut state = self.0.state();
            state.layouts.forget(&id);
            state.pending_nametags.remove(&id);
            state.applied.remove(&id).unwrap_or_default()
        };
        for node in nodes {
            event.player.unset_permission(&node);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Chat and tab list
// ---------------------------------------------------------------------------------------------

struct ChatHandler(Arc<Shared>);

impl EventHandler<PlayerChatEvent> for ChatHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerChatEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if event.cancelled {
            return;
        }
        // Replace the vanilla chat line with the role's format.
        event.cancelled = true;
        let player = &event.player;
        let name = player.get_name();
        let (config, role_name, role) = {
            let state = self.0.state();
            let (role_name, role) = state.data.role_of(&player.get_id().to_string());
            (state.config.clone(), role_name, role)
        };
        let format = config.chat_format.clone();
        let color_permission = config.chat_color_permission.clone();
        let colors = player.has_permission(color_permission).await;

        // The message itself never goes through `&` parsing unless allowed, and never through
        // the format placeholders.
        let (before, after) = format
            .split_once("{message}")
            .unwrap_or((format.as_str(), ""));
        let fill = |part: &str| {
            legacy(
                &config.expand(
                    &part
                        .replace("{name_color}", &role.name_color)
                        .replace("{name}", &name)
                        .replace("{chat_color}", &role.chat_color)
                        .replace("{role}", &role_name),
                ),
            )
        };
        // The prefix is its own component so it can use the resource pack's chat font.
        let (before_prefix, after_prefix) = before.split_once("{prefix}").unwrap_or(("", before));
        let mut prefix = legacy(&config.expand(&role.chat_prefix));
        if let Some(font) = &role.chat_prefix_font {
            prefix = prefix.font(font);
        }
        let head = if before.contains("{prefix}") {
            fill(before_prefix).add_child(prefix)
        } else {
            fill("")
        };
        let message = if colors {
            legacy(&format!("{}{}", role.chat_color, event.message))
        } else {
            legacy(&role.chat_color).add_child(TextComponent::text(&event.message))
        };
        let line = head
            .add_child(fill(after_prefix))
            .add_child(message)
            .add_child(fill(after));
        info!("<{}> {}", name, event.message);
        let json = line.to_json();
        let in_hub = |other: &Player| other.get_world().get_name() == config.hub_world;
        let sender_in_hub = in_hub(player);
        for recipient in server
            .get_all_players()
            .into_iter()
            .filter(|recipient| in_hub(recipient) == sender_in_hub)
        {
            // A chat line from `name`, like CarbonChat's, so clients can show the sender's head.
            match TextComponent::from_json(&json) {
                Ok(line) => recipient.send_chat_from(line, &name),
                Err(error) => warn!(%error, "Could not build a chat line"),
            }
        }
        let _ = event_ref.set(event);
    }
}

struct TabHandler(Arc<Shared>);

impl EventHandler<ServerTickEndEvent> for TabHandler {
    async fn handle(&self, server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        let mut state = self.0.state();
        state.tick += 1;
        resend_nametags(&server, &mut state);
        if state.tick.is_multiple_of(LAYOUT_REFRESH_TICKS) {
            refresh_layout(&server, &mut state);
        }
        if !state
            .tick
            .is_multiple_of(state.config.tab_update_ticks.max(1))
        {
            return;
        }
        for player in server.get_all_players() {
            update_tab(&server, &state, &player);
        }
    }
}

/// Sends the nametag team of freshly joined players again once their client is in the world.
fn resend_nametags(server: &Server, state: &mut State) {
    if state.pending_nametags.is_empty() {
        return;
    }
    let tick = state.tick;
    let mut due = Vec::new();
    state.pending_nametags.retain(|id, ticks| {
        if ticks.iter().any(|at| *at <= tick) {
            due.push(id.clone());
            ticks.retain(|at| *at > tick);
        }
        !ticks.is_empty()
    });
    if due.is_empty() {
        return;
    }
    for player in server.get_all_players() {
        if due.contains(&player.get_id().to_string()) {
            apply(server, state, &player);
        }
    }
}

fn update_tab(server: &Server, state: &State, player: &Player) {
    let id = player.get_id().to_string();
    let (role_name, _) = state.data.role_of(&id);
    let fill = |text: &str| {
        text.replace("{player}", &player.get_name())
            .replace("{role}", &role_name)
            .replace("{online}", &server.get_player_count().to_string())
            .replace("{max}", &server.get_max_players().to_string())
            .replace("{ping}", &player.get_ping().to_string())
            .replace("{tps}", &format!("{:.1}", server.get_tps().min(20.0)))
            .replace("{mspt}", &format!("{:.1}", server.get_mspt()))
    };
    player.set_tab_list_header_footer(
        legacy(&fill(&state.config.tab_header)),
        legacy(&fill(&state.config.tab_footer)),
    );
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Action {
    List,
    Info,
    Create,
    Delete,
    Prefix,
    Nametag,
    TabPrefix,
    ChatFont,
    NameColor,
    ChatColor,
    Weight,
    Default,
    Inherit,
    PermAdd,
    PermRemove,
    Set,
    Reset,
    Reload,
}

struct Handler {
    shared: Arc<Shared>,
    action: Action,
}

fn word(name: &str) -> CommandNode {
    CommandNode::argument(name, &ArgumentType::String(StringType::SingleWord))
}

fn greedy(name: &str) -> CommandNode {
    CommandNode::argument(name, &ArgumentType::String(StringType::Greedy))
}

async fn register_commands(context: &Context, shared: &Arc<Shared>) {
    let permission = permission::Permission {
        node: format!("{PLUGIN_NAME}:command.role"),
        description: "Manage roles".into(),
        default: permission::PermissionDefault::Op(permission::PermissionLevel::Two),
        children: vec![],
    };
    if let Err(error) = context.register_permission(&permission) {
        warn!(%error, "Could not register the role command permission");
    }
    let handler = |action| Handler {
        shared: Arc::clone(shared),
        action,
    };
    let role_arg = || word("role").suggest(RoleSuggestions(Arc::clone(shared)));

    let mut command = Command::new(&["role".to_string(), "roles".to_string()], "Manage roles")
        .execute(handler(Action::List))
        .then(CommandNode::literal("list").execute(handler(Action::List)))
        .then(CommandNode::literal("reload").execute(handler(Action::Reload)));
    for (literal, action) in [
        ("info", Action::Info),
        ("create", Action::Create),
        ("delete", Action::Delete),
        ("default", Action::Default),
    ] {
        command =
            command.then(CommandNode::literal(literal).then(role_arg().execute(handler(action))));
    }
    // `-` clears a text value.
    for (literal, action) in [
        ("prefix", Action::Prefix),
        ("nametag", Action::Nametag),
        ("tabprefix", Action::TabPrefix),
        ("chatfont", Action::ChatFont),
        ("namecolor", Action::NameColor),
        ("chatcolor", Action::ChatColor),
        ("weight", Action::Weight),
        ("inherit", Action::Inherit),
        ("permadd", Action::PermAdd),
        ("permremove", Action::PermRemove),
    ] {
        command = command.then(
            CommandNode::literal(literal)
                .then(role_arg().then(greedy("value").execute(handler(action)))),
        );
    }
    command = command
        .then(
            CommandNode::literal("set").then(
                word("player")
                    .suggest(PlayerSuggestions)
                    .then(role_arg().execute(handler(Action::Set))),
            ),
        )
        .then(
            CommandNode::literal("reset").then(
                word("player")
                    .suggest(PlayerSuggestions)
                    .execute(handler(Action::Reset)),
            ),
        );
    context
        .register_command(command, "command.role".to_string())
        .await;
}

fn string_arg(args: &ConsumedArgs, name: &str) -> Option<String> {
    match args.get_value(name) {
        Arg::Simple(value) => Some(value),
        _ => None,
    }
}

fn valid_role_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ROLE_NAME_LENGTH
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

impl CommandHandler for Handler {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> pumpkin_plugin_api::Result<i32, CommandError> {
        let config = self.shared.state().config.clone();
        if !sender.has_permission_level(PermissionLevel::Two) {
            sender.send_error(config.message("&cAlleen operators kunnen rollen beheren."));
            return Ok(0);
        }
        let role = string_arg(&args, "role").map(|role| role.to_lowercase());
        let value = string_arg(&args, "value");
        let reply = |text: &str| sender.send_message(config.message(text));

        if let Action::Reload = self.action {
            self.shared.load();
            apply_all(&server, &self.shared);
            reply("Config en rollen herladen.");
            return Ok(1);
        }

        let mut state = self.shared.state();
        match self.action {
            Action::List => {
                let mut roles: Vec<_> = state.data.roles.iter().collect();
                roles.sort_by_key(|(_, role)| -role.weight);
                reply(&format!("&7Rollen ({}):", roles.len()));
                for (name, role) in roles {
                    let count = state
                        .data
                        .players
                        .values()
                        .filter(|a| a.role == *name)
                        .count();
                    let default = if *name == state.data.default_role {
                        " &8(standaard)"
                    } else {
                        ""
                    };
                    sender.send_message(legacy(&format!(
                        " &8- &d{name}{default} &8| &7gewicht &f{} &8| &7{count} speler(s) &8| {}{}Voorbeeld",
                        role.weight, config.expand(&role.chat_prefix), role.name_color
                    )));
                }
                return Ok(1);
            }
            Action::Create => {
                let Some(role) = role else { return Ok(0) };
                if !valid_role_name(&role) {
                    reply(&format!(
                        "&cGebruik maximaal {MAX_ROLE_NAME_LENGTH} kleine letters, cijfers, _ of -."
                    ));
                    return Ok(0);
                }
                if state.data.roles.contains_key(&role) {
                    reply(&format!("&cRol &f{role}&c bestaat al."));
                    return Ok(0);
                }
                state.data.roles.insert(
                    role.clone(),
                    Role {
                        chat_prefix: format!("&8[&7{role}&8] "),
                        nametag_prefix: format!("&7[{role}] "),
                        ..Role::default()
                    },
                );
                reply(&format!("Rol &d{role}&7 aangemaakt."));
            }
            Action::Set | Action::Reset => {
                let Some(player_name) = string_arg(&args, "player") else {
                    return Ok(0);
                };
                let Some(target) = server.get_player_by_name(&player_name) else {
                    reply(&format!("&cSpeler &f{player_name}&c is niet online."));
                    return Ok(0);
                };
                let id = target.get_id().to_string();
                let message = if let Action::Set = self.action {
                    let Some(role) = role else { return Ok(0) };
                    if !state.data.roles.contains_key(&role) {
                        reply(&format!("&cRol &f{role}&c bestaat niet."));
                        return Ok(0);
                    }
                    state.data.players.insert(
                        id,
                        Assignment {
                            name: target.get_name(),
                            role: role.clone(),
                        },
                    );
                    format!("&d{}&7 heeft nu de rol &d{role}&7.", target.get_name())
                } else {
                    state.data.players.remove(&id);
                    format!(
                        "&d{}&7 heeft weer de standaardrol &d{}&7.",
                        target.get_name(),
                        state.data.default_role
                    )
                };
                apply(&server, &mut state, &target);
                self.shared.save(&state);
                drop(state);
                reply(&message);
                target.send_system_message(
                    config.message(&format!(
                        "Je rol is nu &d{}&7.",
                        self.shared
                            .state()
                            .data
                            .role_of(&target.get_id().to_string())
                            .0
                    )),
                    false,
                );
                return Ok(1);
            }
            _ => {
                let Some(role) = role else { return Ok(0) };
                if !state.data.roles.contains_key(&role) {
                    reply(&format!("&cRol &f{role}&c bestaat niet."));
                    return Ok(0);
                }
                match edit_role(&mut state.data, self.action, &role, value.as_deref()) {
                    Ok(Some(message)) => reply(&message),
                    Ok(None) => {
                        show_role(&state.data, &role, &sender, &config);
                        return Ok(1);
                    }
                    Err(message) => {
                        reply(&format!("&c{message}"));
                        return Ok(0);
                    }
                }
            }
        }
        self.shared.save(&state);
        drop(state);
        apply_all(&server, &self.shared);
        Ok(1)
    }
}

/// Command input loses trailing spaces, so a prefix gets one back before the name.
fn with_space(prefix: String) -> String {
    if prefix.is_empty() || prefix.ends_with(' ') {
        prefix
    } else {
        format!("{prefix} ")
    }
}

/// Changes a role. `Ok(None)` means nothing changed (for `info`).
fn edit_role(
    data: &mut Data,
    action: Action,
    name: &str,
    value: Option<&str>,
) -> Result<Option<String>, String> {
    let text = || {
        value
            .map(|value| {
                if value == "-" {
                    String::new()
                } else {
                    value.to_string()
                }
            })
            .ok_or_else(|| "Geef een waarde op.".to_string())
    };
    let message = match action {
        Action::Info => return Ok(None),
        Action::Delete => {
            if name == data.default_role {
                return Err("De standaardrol kan niet verwijderd worden.".into());
            }
            data.roles.remove(name);
            data.players.retain(|_, assignment| assignment.role != name);
            for role in data.roles.values_mut() {
                role.inherits.retain(|parent| parent != name);
            }
            format!("Rol &d{name}&7 verwijderd; spelers hebben nu de standaardrol.")
        }
        Action::Default => {
            data.default_role = name.to_string();
            format!("&d{name}&7 is nu de standaardrol.")
        }
        _ => {
            let value = text()?;
            let inherits_from = |data: &Data, parent: &str| {
                parent == name || data.permissions_chain(parent).contains(name)
            };
            if let Action::Inherit = action
                && !value.is_empty()
            {
                if !data.roles.contains_key(&value) {
                    return Err(format!("Rol {value} bestaat niet."));
                }
                if inherits_from(data, &value) {
                    return Err("Dat zou een kring van overerving maken.".into());
                }
            }
            let role = data
                .roles
                .get_mut(name)
                .ok_or_else(|| format!("Rol {name} bestaat niet."))?;
            match action {
                Action::Prefix => role.chat_prefix = with_space(value),
                Action::Nametag => role.nametag_prefix = with_space(value),
                Action::ChatFont => {
                    role.chat_prefix_font = (!value.is_empty()).then(|| value.trim().to_string());
                }
                Action::TabPrefix => {
                    role.tab_prefix = (!value.is_empty()).then(|| with_space(value));
                }
                Action::NameColor => role.name_color = value,
                Action::ChatColor => role.chat_color = value,
                Action::Weight => {
                    role.weight = value
                        .trim()
                        .parse()
                        .map_err(|_| "Het gewicht moet een geheel getal zijn.".to_string())?;
                }
                Action::Inherit => {
                    if value.is_empty() {
                        role.inherits.clear();
                    } else if !role.inherits.contains(&value) {
                        role.inherits.push(value);
                    }
                }
                Action::PermAdd => {
                    if value.contains(char::is_whitespace) {
                        return Err("Een permissie heeft geen spaties.".into());
                    }
                    if !role.permissions.contains(&value) {
                        role.permissions.push(value);
                    }
                }
                Action::PermRemove => role.permissions.retain(|node| *node != value),
                _ => {}
            }
            format!("Rol &d{name}&7 bijgewerkt.")
        }
    };
    Ok(Some(message))
}

impl Data {
    /// Every role `name` inherits from, directly or not.
    fn permissions_chain(&self, name: &str) -> HashSet<String> {
        let mut seen = HashSet::new();
        let mut stack = vec![name.to_string()];
        while let Some(name) = stack.pop() {
            if let Some(role) = self.roles.get(&name) {
                for parent in &role.inherits {
                    if seen.insert(parent.clone()) {
                        stack.push(parent.clone());
                    }
                }
            }
        }
        seen
    }
}

fn show_role(data: &Data, name: &str, sender: &CommandSender, config: &Config) {
    let Some(role) = data.roles.get(name) else {
        return;
    };
    let line = |label: &str, value: &str| {
        let line = legacy(&format!(" &8- &7{label}: "));
        let line = line.add_child(legacy(value));
        sender.send_message(line);
    };
    // A prefix as it looks, then its codes as plain text so they can be copied.
    let prefix_line = |label: &str, value: &str| {
        let line = legacy(&format!(" &8- &7{label}: "))
            .add_child(legacy(&format!("{}&r", config.expand(value))))
            .add_child(legacy("&8(").add_child(TextComponent::text(value)))
            .add_child(legacy("&8)"));
        sender.send_message(line);
    };
    sender.send_message(config.message(&format!("Rol &d{name}")));
    prefix_line("chat prefix", &role.chat_prefix);
    line(
        "chat font",
        &format!(
            "&f{}",
            role.chat_prefix_font.as_deref().unwrap_or("standaard")
        ),
    );
    prefix_line("nametag prefix", &role.nametag_prefix);
    line(
        "tab prefix",
        &role
            .tab_prefix
            .clone()
            .unwrap_or_else(|| "&8(zelfde als chat)".into()),
    );
    line("naamkleur", &format!("{}voorbeeld", role.name_color));
    line("chatkleur", &format!("{}voorbeeld", role.chat_color));
    line("gewicht", &format!("&f{}", role.weight));
    line(
        "erft van",
        &format!(
            "&f{}",
            if role.inherits.is_empty() {
                "-".into()
            } else {
                role.inherits.join(", ")
            }
        ),
    );
    line(
        "permissies",
        &format!(
            "&f{}",
            if role.permissions.is_empty() {
                "-".into()
            } else {
                role.permissions.join(", ")
            }
        ),
    );
}

struct RoleSuggestions(Arc<Shared>);

impl CommandSuggestionHandler for RoleSuggestions {
    async fn suggest(
        &self,
        _sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let roles = self.0.state().data.roles.keys().cloned().collect();
        suggestions(&request, roles)
    }
}

struct PlayerSuggestions;

impl CommandSuggestionHandler for PlayerSuggestions {
    async fn suggest(
        &self,
        _sender: CommandSender,
        server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let names = server
            .get_all_players()
            .iter()
            .map(Player::get_name)
            .collect();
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

pumpkin_plugin_api::register_plugin!(RolesPlugin);
