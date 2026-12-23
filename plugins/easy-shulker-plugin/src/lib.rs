//! Server side of the Easy Shulker Boxes mod: shulker boxes and ender chests that players use from
//! inside a screen, without placing them.

mod click;
mod protocol;

use std::{
    collections::HashMap,
    hash::{BuildHasher, Hasher, RandomState},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use pumpkin_plugin_api::{
    Context, JavaMinecraftVersion, JavaPlayer, Player, Plugin, PluginMetadata, Screen, Server,
    common::GameMode,
    events::{
        EventHandler, EventPriority, EventRef, InventoryClickEvent, InventoryCloseEvent,
        InventoryInteractEvent, InventoryOpenEvent, PlayerChangedWorldEvent,
        PlayerCustomPayloadEvent, PlayerLeaveEvent, PlayerRespawnEvent, ServerTickEndEvent,
    },
    wit::pumpkin::plugin::sounds::{Sound, SoundCategory},
};
use tracing::info;

use click::{Click, ClickSound};
use protocol::{ControlScheme, NO_SELECTED_ITEM};

/// Ticks between a respawn or world change and the sync, so the client has its new player by then.
const RESYNC_DELAY: u8 = 2;
/// How far players hear a sound with a volume of at most 1.
const SOUND_RANGE: f64 = 16.0;

struct ModClient {
    scheme: ControlScheme,
    selected_item: i32,
    /// Whether the open screen can be the ender chest, whose slots are then sent as they change.
    watches_ender_chest: bool,
    /// The ender chest slots the client was last told.
    sent: Vec<Vec<u8>>,
    resync_in: Option<u8>,
}

impl Default for ModClient {
    fn default() -> Self {
        Self {
            scheme: ControlScheme::default(),
            selected_item: NO_SELECTED_ITEM,
            watches_ender_chest: false,
            sent: Vec::new(),
            resync_in: None,
        }
    }
}

/// Players whose client has the mod, by UUID.
#[derive(Clone, Default)]
struct Clients(Arc<Mutex<HashMap<String, ModClient>>>);

impl Clients {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, ModClient>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, player: &Player, update: impl FnOnce(&mut ModClient)) {
        if let Some(client) = self.lock().get_mut(&player.get_id().to_string()) {
            update(client);
        }
    }

    async fn sync_ender_chest(&self, player: &Player, java: &JavaPlayer) {
        let Some(slots) = protocol::encode_ender_chest(player, java).await else {
            return;
        };
        protocol::send_ender_chest(java, &slots).await;
        self.update(player, |client| client.sent = slots);
    }

    async fn sync_changed_slots(&self, player: &Player, java: &JavaPlayer) {
        let Some(slots) = protocol::encode_ender_chest(player, java).await else {
            return;
        };
        let mut changed = Vec::new();
        self.update(player, |client| {
            for (index, slot) in slots.iter().enumerate() {
                if client.sent.get(index) != Some(slot) {
                    changed.push(index);
                }
            }
            if !changed.is_empty() {
                client.sent.clone_from(&slots);
            }
        });
        for index in changed {
            protocol::send_ender_chest_slot(java, index, &slots[index]).await;
        }
    }
}

struct EasyShulkerBoxesPlugin {
    clients: Clients,
}

impl Plugin for EasyShulkerBoxesPlugin {
    fn new() -> Self {
        Self {
            clients: Clients::default(),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "pumpkin-easy-shulker-boxes".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Jeff".into()],
            description: "Server-side Easy Shulker Boxes support".into(),
            dependencies: vec![],
            permissions: vec![],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        macro_rules! handler {
            ($handler:ident, $event:ty, $blocking:expr) => {
                context.register_event_handler::<$event, _>(
                    $handler(self.clients.clone()),
                    EventPriority::Normal,
                    $blocking,
                );
            };
        }
        // Blocking, so messages and clicks keep the order the client sent them in
        handler!(PayloadHandler, PlayerCustomPayloadEvent, true);
        handler!(InteractHandler, InventoryInteractEvent, true);
        handler!(CancelledClickHandler, InventoryClickEvent, false);
        handler!(OpenHandler, InventoryOpenEvent, false);
        handler!(CloseHandler, InventoryCloseEvent, false);
        handler!(RespawnHandler, PlayerRespawnEvent, false);
        handler!(ChangedWorldHandler, PlayerChangedWorldEvent, false);
        handler!(LeaveHandler, PlayerLeaveEvent, false);
        handler!(TickHandler, ServerTickEndEvent, false);
        info!("Easy Shulker Boxes support loaded");
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        Ok(())
    }
}

struct PayloadHandler(Clients);

impl EventHandler<PlayerCustomPayloadEvent> for PayloadHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerCustomPayloadEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        let player = &event.player;
        match event.channel.as_str() {
            protocol::REGISTER => self.register(player, &event.data).await,
            protocol::CONTROL_SCHEME => {
                if let Some(scheme) = protocol::read_control_scheme(&event.data) {
                    self.0.update(player, |client| client.scheme = scheme);
                }
            }
            protocol::SELECTED_ITEM => {
                if let Some(selected) = protocol::read_selected_item(&event.data) {
                    self.0
                        .update(player, |client| client.selected_item = selected);
                }
            }
            protocol::CREATIVE_ENDER_CHEST => self.set_ender_chest(player, &event.data).await,
            _ => {}
        }
    }
}

impl PayloadHandler {
    /// Fabric clients list their channels right after the login packet, and accept the server's
    /// list from then on.
    async fn register(&self, player: &Player, channels: &[u8]) {
        let has_mod = channels
            .split(|byte| *byte == 0)
            .any(|channel| channel == protocol::HANDSHAKE.as_bytes());
        let Some(java) = player.as_java().filter(|_| has_mod) else {
            return;
        };
        // Earlier versions of the mod number their channels differently
        if !matches!(
            java.get_version(),
            JavaMinecraftVersion::V263 | JavaMinecraftVersion::V264 | JavaMinecraftVersion::V2641
        ) {
            return;
        }
        self.0
            .lock()
            .insert(player.get_id().to_string(), ModClient::default());
        protocol::send_channels(&java).await;
        protocol::send_item_storages(&java).await;
        self.0.sync_ender_chest(player, &java).await;
    }

    /// The creative inventory only exists on the client, so it sends what it did to the ender chest.
    async fn set_ender_chest(&self, player: &Player, data: &[u8]) {
        let has_mod = self.0.lock().contains_key(&player.get_id().to_string());
        if !has_mod || player.get_gamemode() != GameMode::Creative {
            return;
        }
        let Some(items) = player
            .as_java()
            .and_then(|java| protocol::read_ender_chest(&java, data))
        else {
            return;
        };
        for (slot, item) in items.into_iter().enumerate() {
            player.set_ender_chest_item(slot as u8, item).await;
        }
    }
}

/// Runs after all click handlers and only for clicks none of them cancelled, so menus that lock
/// their slots always win.
struct InteractHandler(Clients);

impl EventHandler<InventoryInteractEvent> for InteractHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, InventoryInteractEvent>) {
        let Ok(Some(pickup)) = event_ref.pickup() else {
            return;
        };
        let Ok(event) = event_ref.get() else {
            return;
        };
        let player = &event.player;
        let settings = self
            .0
            .lock()
            .get(&player.get_id().to_string())
            .map(|client| (client.scheme, client.selected_item));
        let Some((scheme, selected_item)) = settings.filter(|_| !event.cancelled) else {
            return;
        };
        let inventory = player.get_inventory();
        let Some(click) = Click::load(&inventory, pickup, scheme, selected_item).await else {
            return;
        };
        let ender_chest = || player.get_ender_chest().get_all_items();
        let Some(result) = click.run(ender_chest).await else {
            return;
        };
        let _ = event_ref.set_handled();
        self.0.update(player, |client| {
            client.selected_item = result.selected_item;
        });
        if let Some(sound) = result.sound {
            play_to_others(&server, player, sound);
        }
        if result.used_ender_chest
            && let Some(java) = player.as_java()
        {
            self.0.sync_ender_chest(player, &java).await;
        }
    }
}

/// The client already plays the sound for the player who clicked.
fn play_to_others(server: &Server, player: &Player, sound: ClickSound) {
    let random = RandomState::new().build_hasher().finish() as u16;
    let random_pitch = 0.8 + f32::from(random) / f32::from(u16::MAX) * 0.4;
    let (sound, volume, pitch) = match sound {
        ClickSound::Insert => (Sound::ItemBundleInsert, 0.8, random_pitch),
        ClickSound::InsertFail => (Sound::ItemBundleInsertFail, 1.0, 1.0),
        ClickSound::Remove => (Sound::ItemBundleRemoveOne, 0.8, random_pitch),
    };
    let id = player.get_id().to_string();
    let world = player.get_world().get_name();
    let position = player.get_position();
    for other in server.get_all_players() {
        let (x, y, z) = other.get_position();
        let distance_squared =
            (x - position.0).powi(2) + (y - position.1).powi(2) + (z - position.2).powi(2);
        if distance_squared < SOUND_RANGE * SOUND_RANGE
            && other.get_id().to_string() != id
            && other.get_world().get_name() == world
        {
            other.play_sound_at(position, sound, SoundCategory::Players, volume, pitch);
        }
    }
}

/// The client already changed its own copy of the ender chest for a click that was then refused.
struct CancelledClickHandler(Clients);

impl EventHandler<InventoryClickEvent> for CancelledClickHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryClickEvent>) {
        if let Ok(event) = event_ref.get()
            && event.cancelled
        {
            self.0
                .update(&event.player, |client| client.resync_in = Some(0));
        }
    }
}

struct OpenHandler(Clients);

impl EventHandler<InventoryOpenEvent> for OpenHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryOpenEvent>) {
        if let Ok(event) = event_ref.get()
            && !event.cancelled
            && event.window_type == Some(Screen::Generic9x3)
        {
            self.0.update(&event.player, |client| {
                client.watches_ender_chest = true;
                client.resync_in = Some(0);
            });
        }
    }
}

struct CloseHandler(Clients);

impl EventHandler<InventoryCloseEvent> for CloseHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, InventoryCloseEvent>) {
        if let Ok(event) = event_ref.get() {
            self.0.update(&event.player, |client| {
                if client.watches_ender_chest {
                    client.watches_ender_chest = false;
                    client.resync_in = Some(0);
                }
            });
        }
    }
}

struct RespawnHandler(Clients);

impl EventHandler<PlayerRespawnEvent> for RespawnHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerRespawnEvent>) {
        if let Ok(event) = event_ref.get() {
            self.0.update(&event.player, |client| {
                // The client keeps the selection on its player, which it replaces here
                client.selected_item = NO_SELECTED_ITEM;
                client.resync_in = Some(RESYNC_DELAY);
            });
        }
    }
}

struct ChangedWorldHandler(Clients);

impl EventHandler<PlayerChangedWorldEvent> for ChangedWorldHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerChangedWorldEvent>) {
        if let Ok(event) = event_ref.get() {
            self.0.update(&event.player, |client| {
                // The client keeps the selection on its player, which it replaces here
                client.selected_item = NO_SELECTED_ITEM;
                client.resync_in = Some(RESYNC_DELAY);
            });
        }
    }
}

struct LeaveHandler(Clients);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerLeaveEvent>) {
        if let Ok(event) = event_ref.get() {
            self.0.lock().remove(&event.player.get_id().to_string());
        }
    }
}

struct TickHandler(Clients);

impl EventHandler<ServerTickEndEvent> for TickHandler {
    async fn handle(&self, server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        let mut resync = Vec::new();
        let mut watching = Vec::new();
        for (id, client) in self.0.lock().iter_mut() {
            match client.resync_in {
                Some(0) => {
                    client.resync_in = None;
                    resync.push(id.clone());
                }
                Some(ticks) => client.resync_in = Some(ticks - 1),
                None if client.watches_ender_chest => watching.push(id.clone()),
                None => {}
            }
        }
        if resync.is_empty() && watching.is_empty() {
            return;
        }
        for player in server.get_all_players() {
            let id = player.get_id().to_string();
            let Some(java) = player.as_java() else {
                continue;
            };
            if resync.contains(&id) {
                self.0.sync_ender_chest(&player, &java).await;
            } else if watching.contains(&id) {
                self.0.sync_changed_slots(&player, &java).await;
            }
        }
    }
}

pumpkin_plugin_api::register_plugin!(EasyShulkerBoxesPlugin);
