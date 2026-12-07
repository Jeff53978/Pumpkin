//! Server-side AppleSkin support.
//!
//! Vanilla only syncs saturation when it reaches 0 and never syncs exhaustion, so the AppleSkin
//! client can't show either on a server without this. This plugin sends the same payloads as
//! AppleSkin's own server side (`squeek.appleskin.network.SyncHandler`, 1.21.11-fabric):
//!
//! - `appleskin:saturation`: one float, whenever the saturation changes.
//! - `appleskin:exhaustion`: one float, when it moved at least 0.01 since the last send.
//! - `appleskin:natural_regeneration`: one boolean, when the game rule differs from what the
//!   client assumes (it starts at `true`).
//!
//! Clients without AppleSkin ignore unknown payloads.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Server,
    events::{
        EventData, EventHandler, EventPriority, PlayerJoinEvent, PlayerLeaveEvent,
        ServerTickEndEvent,
    },
    wit::pumpkin::plugin::game_rules::GameRule,
};
use tracing::info;

const SATURATION: &str = "appleskin:saturation";
const EXHAUSTION: &str = "appleskin:exhaustion";
const NATURAL_REGENERATION: &str = "appleskin:natural_regeneration";
/// AppleSkin's `SyncHandler` only resends exhaustion after this much change.
const EXHAUSTION_THRESHOLD: f32 = 0.01;

/// What a client was last told.
#[derive(Default)]
struct Synced {
    saturation: Option<f32>,
    exhaustion: Option<f32>,
    /// The client assumes `true` until told otherwise.
    natural_regeneration: Option<bool>,
}

type Players = Arc<Mutex<HashMap<String, Synced>>>;

struct AppleSkinPlugin {
    players: Players,
}

impl Plugin for AppleSkinPlugin {
    fn new() -> Self {
        Self {
            players: Arc::default(),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "pumpkin-appleskin".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "Server-side AppleSkin support".into(),
            dependencies: vec![],
            permissions: vec![],
        }
    }

    fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        context.register_event_handler(
            SyncHandler(Arc::clone(&self.players)),
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler(
            ResetHandler(Arc::clone(&self.players)),
            EventPriority::Normal,
            false,
        )?;
        context.register_event_handler(
            LeaveHandler(Arc::clone(&self.players)),
            EventPriority::Normal,
            false,
        )?;
        info!("AppleSkin sync loaded");
        Ok(())
    }

    fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        Ok(())
    }
}

struct SyncHandler(Players);

impl EventHandler<ServerTickEndEvent> for SyncHandler {
    fn handle(
        &self,
        server: Server,
        event: EventData<ServerTickEndEvent>,
    ) -> EventData<ServerTickEndEvent> {
        let mut players = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for player in server.get_all_players() {
            // Bedrock players have no AppleSkin.
            let Some(java) = player.as_java() else {
                continue;
            };
            let synced = players.entry(player.get_id().to_string()).or_default();

            let saturation = player.get_saturation();
            if synced.saturation != Some(saturation) {
                java.send_custom_payload(SATURATION, &saturation.to_be_bytes());
                synced.saturation = Some(saturation);
            }

            let exhaustion = player.get_exhaustion();
            if synced
                .exhaustion
                .is_none_or(|last| (last - exhaustion).abs() >= EXHAUSTION_THRESHOLD)
            {
                java.send_custom_payload(EXHAUSTION, &exhaustion.to_be_bytes());
                synced.exhaustion = Some(exhaustion);
            }

            let natural_regeneration = player
                .get_world()
                .get_game_rule_bool(GameRule::NaturalHealthRegeneration)
                .unwrap_or(true);
            if synced.natural_regeneration.unwrap_or(true) != natural_regeneration {
                java.send_custom_payload(NATURAL_REGENERATION, &[u8::from(natural_regeneration)]);
            }
            synced.natural_regeneration = Some(natural_regeneration);
        }
        event
    }
}

/// A (re)joining client knows nothing yet.
struct ResetHandler(Players);

impl EventHandler<PlayerJoinEvent> for ResetHandler {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerJoinEvent>,
    ) -> EventData<PlayerJoinEvent> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&event.player.get_id().to_string());
        event
    }
}

struct LeaveHandler(Players);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    fn handle(
        &self,
        _server: Server,
        event: EventData<PlayerLeaveEvent>,
    ) -> EventData<PlayerLeaveEvent> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&event.player.get_id().to_string());
        event
    }
}

pumpkin_plugin_api::register_plugin!(AppleSkinPlugin);
