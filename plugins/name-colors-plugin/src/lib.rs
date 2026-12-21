//! A name colour for every player, in chat, on the tab list and above their head.
//!
//! A player gets a random colour the first time they join and keeps it on every rejoin. Two
//! players online at once never share one: whoever joins second gets another colour for that
//! visit, and their own colour comes back the next time it is free.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    CollisionRule, Context, NametagVisibility, Plugin, PluginMetadata, Server, TeamSettings,
    common::{NamedColor, RgbColor},
    events::{
        EventHandler, EventPriority, EventRef, PlayerChatEvent, PlayerJoinEvent, PlayerLeaveEvent,
        ServerTickEndEvent,
    },
    player::Player,
    text::TextComponent,
};
use tracing::{info, warn};

const PLUGIN_NAME: &str = "pumpkin-name-colors";
const COLORS_FILE: &str = "colors.json";
const TEAM_PREFIX: &str = "name_color_";
/// Ticks after joining at which the colour is sent again, once the client is in the world.
const RESEND_DELAYS: [u64; 3] = [10, 40, 120];
/// The theme colour, `#ff69b4`.
const THEME_PINK: RgbColor = RgbColor {
    r: 0xFF,
    g: 0x69,
    b: 0xB4,
};

/// Colours that read well on the dark chat and tab background.
const PALETTE: [NamedColor; 10] = [
    NamedColor::Gold,
    NamedColor::Yellow,
    NamedColor::Green,
    NamedColor::Aqua,
    NamedColor::Red,
    NamedColor::LightPurple,
    NamedColor::Blue,
    NamedColor::DarkGreen,
    NamedColor::DarkAqua,
    NamedColor::DarkRed,
];

fn team_name(index: usize) -> String {
    format!("{TEAM_PREFIX}{index}")
}

struct State {
    /// The colour each player keeps between visits.
    preferred: BTreeMap<String, usize>,
    /// The colour of each player who is online now.
    current: HashMap<String, usize>,
    /// Players whose colour is sent again at the given ticks after they joined.
    pending: HashMap<String, Vec<u64>>,
    tick: u64,
    random: u64,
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

    fn save(&self, preferred: &BTreeMap<String, usize>) {
        match serde_json::to_string_pretty(preferred) {
            Ok(contents) => {
                let path = self.data_dir.join(COLORS_FILE);
                let temporary = path.with_extension("tmp");
                if let Err(error) =
                    fs::write(&temporary, contents).and_then(|()| fs::rename(&temporary, &path))
                {
                    warn!(path = %path.display(), %error, "Could not save the name colours");
                }
            }
            Err(error) => warn!(%error, "Could not encode the name colours"),
        }
    }
}

impl State {
    fn next_random(&mut self) -> u64 {
        // SplitMix64.
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.random;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    /// The colour for a player who just joined: their own when nobody online has it, else a
    /// random free one, else a random one.
    fn assign(&mut self, id: &str) -> usize {
        let taken: Vec<usize> = self
            .current
            .iter()
            .filter(|(other, _)| other.as_str() != id)
            .map(|(_, index)| *index)
            .collect();
        let free: Vec<usize> = (0..PALETTE.len())
            .filter(|index| !taken.contains(index))
            .collect();
        let preferred = self.preferred.get(id).copied();
        let index = match preferred {
            Some(index) if free.contains(&index) => index,
            _ => {
                let pool: Vec<usize> = if free.is_empty() {
                    (0..PALETTE.len()).collect()
                } else {
                    free
                };
                pool[(self.next_random() % pool.len() as u64) as usize]
            }
        };
        if preferred.is_none() {
            self.preferred.insert(id.to_string(), index);
        }
        self.current.insert(id.to_string(), index);
        index
    }
}

/// Creates the teams of every colour in every world, so the colour shows above the head in all
/// of them.
fn sync_teams(server: &Server) {
    for world in server.get_all_worlds() {
        let scoreboard = world.get_scoreboard();
        let existing = scoreboard.get_teams();
        for (index, color) in PALETTE.iter().enumerate() {
            let team = team_name(index);
            let settings = TeamSettings {
                display_name: TextComponent::text(&team),
                friendly_fire: true,
                see_friendly_invisibles: false,
                nametag_visibility: NametagVisibility::Always,
                collision_rule: CollisionRule::Always,
                color: *color,
                prefix: TextComponent::text(""),
                suffix: TextComponent::text(""),
            };
            if existing.contains(&team) {
                scoreboard.update_team(&team, settings);
            } else {
                scoreboard.create_team(&team, settings);
            }
        }
    }
}

/// Puts the player in the team of their colour and gives their tab entry the same colour.
fn apply(server: &Server, state: &State, player: &Player) {
    let Some(index) = state.current.get(&player.get_id().to_string()).copied() else {
        return;
    };
    let name = player.get_name();
    let team = team_name(index);
    for world in server.get_all_worlds() {
        // Always resend: a joining client may not have processed the team packets yet.
        world.get_scoreboard().add_player_to_team(&team, &name);
    }
    player.set_tab_list_name(Some(TextComponent::text(&name).color_named(PALETTE[index])));
    player.set_tab_list_header_footer(
        TextComponent::text("\nJeff's Survival\n").color_rgb(THEME_PINK),
        TextComponent::text(""),
    );
}

struct NameColorsPlugin;

impl Plugin for NameColorsPlugin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: PLUGIN_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "A random name colour per player".into(),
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
        let preferred: BTreeMap<String, usize> = fs::read_to_string(data_dir.join(COLORS_FILE))
            .ok()
            .and_then(|contents| serde_json::from_str(&contents).ok())
            .unwrap_or_default();
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64);
        let shared = Arc::new(Shared {
            data_dir,
            state: Mutex::new(State {
                preferred,
                current: HashMap::new(),
                pending: HashMap::new(),
                tick: 0,
                random: seed,
            }),
        });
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
            TickHandler(Arc::clone(&shared)),
            EventPriority::Normal,
            false,
        );
        // Players who are already online when the plugin loads.
        let server = context.get_server();
        sync_teams(&server);
        {
            let mut state = shared.state();
            for player in server.get_all_players() {
                state.assign(&player.get_id().to_string());
                apply(&server, &state, &player);
            }
            shared.save(&state.preferred);
        }
        info!("Name colours loaded");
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
        let id = event.player.get_id().to_string();
        sync_teams(&server);
        let mut state = self.0.state();
        let known = state.preferred.len();
        state.assign(&id);
        if state.preferred.len() != known {
            self.0.save(&state.preferred);
        }
        apply(&server, &state, &event.player);
        let tick = state.tick;
        state
            .pending
            .insert(id, RESEND_DELAYS.iter().map(|delay| tick + delay).collect());
    }
}

struct LeaveHandler(Arc<Shared>);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let id = event.player.get_id().to_string();
        let mut state = self.0.state();
        state.current.remove(&id);
        state.pending.remove(&id);
    }
}

struct TickHandler(Arc<Shared>);

impl EventHandler<ServerTickEndEvent> for TickHandler {
    async fn handle(&self, server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        let mut state = self.0.state();
        state.tick += 1;
        if state.pending.is_empty() {
            return;
        }
        let tick = state.tick;
        let mut due = Vec::new();
        state.pending.retain(|id, ticks| {
            if ticks.iter().any(|at| *at <= tick) {
                due.push(id.clone());
                ticks.retain(|at| *at > tick);
            }
            !ticks.is_empty()
        });
        for player in server.get_all_players() {
            if due.contains(&player.get_id().to_string()) {
                apply(&server, &state, &player);
            }
        }
    }
}

struct ChatHandler(Arc<Shared>);

impl EventHandler<PlayerChatEvent> for ChatHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerChatEvent>) {
        let Ok(mut event) = event_ref.get() else {
            return;
        };
        if event.cancelled {
            return;
        }
        // Replace the vanilla chat line: the whole `<name>` takes the player's colour.
        event.cancelled = true;
        let name = event.player.get_name();
        let color = {
            let state = self.0.state();
            state
                .current
                .get(&event.player.get_id().to_string())
                .map(|index| PALETTE[*index])
        };
        let mut head = TextComponent::text(&format!("<{name}>"));
        if let Some(color) = color {
            head = head.color_named(color);
        }
        // Siblings, not children of the name: a child would inherit its colour.
        let line = TextComponent::text("")
            .add_child(head)
            .add_child(TextComponent::text(" ").color_named(NamedColor::White))
            .add_child(TextComponent::text(&event.message).color_named(NamedColor::White));
        info!("<{}> {}", name, event.message);
        let json = line.to_json();
        for recipient in server.get_all_players() {
            // A chat line from `name`, so clients can show the sender's head.
            match TextComponent::from_json(&json) {
                Ok(line) => recipient.send_chat_from(line, &name),
                Err(error) => warn!(%error, "Could not build a chat line"),
            }
        }
        let _ = event_ref.set(event);
    }
}

pumpkin_plugin_api::register_plugin!(NameColorsPlugin);
