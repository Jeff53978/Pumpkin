use crate::{
    entity::{NBTStorage, player::Player},
    server::Server,
};
use crossbeam::atomic::AtomicCell;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_inventory::screen_handler::ScreenHandler;
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_world::data::player_data::{PlayerDataError, PlayerDataStorage};
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tracing::{debug, error};
use uuid::Uuid;

/// Player NBT captured at one point in time, ordered by `generation`.
struct PlayerDataSnapshot {
    uuid: Uuid,
    generation: u64,
    nbt: NbtCompound,
}

/// Helper for managing player data in the server context.
///
/// This struct provides server-wide access to the `PlayerDataStorage` and
/// convenience methods for player handling.
pub struct ServerPlayerData {
    storage: Arc<PlayerDataStorage>,
    save_interval: Duration,
    last_save: AtomicCell<Instant>,
    next_generation: AtomicU64,
    /// Generation of the last snapshot written for each player. Writes hold this lock, so
    /// saves of one file never overlap and an older snapshot never replaces a newer one.
    saved_generations: Arc<Mutex<FxHashMap<Uuid, u64>>>,
}

impl ServerPlayerData {
    /// Creates a new `ServerPlayerData` with specified configuration.
    pub fn new(data_path: impl Into<PathBuf>, save_interval: Duration, enabled: bool) -> Self {
        Self {
            storage: Arc::new(PlayerDataStorage::new(data_path, enabled)),
            save_interval,
            last_save: AtomicCell::new(Instant::now()),
            next_generation: AtomicU64::new(0),
            saved_generations: Arc::default(),
        }
    }

    /// Handles a player leaving the server.
    ///
    /// This function saves player data when they disconnect.
    ///
    /// # Arguments
    ///
    /// * `player` - The player who left.
    ///
    /// # Returns
    ///
    /// A Result indicating success or the error that occurred.
    pub fn handle_player_leave(&self, player: &Arc<Player>) -> Result<(), PlayerDataError> {
        player
            .player_screen_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_closed(player.as_ref());
        player.on_handled_screen_closed();

        self.extract_data_and_save_player(player)
    }

    /// Performs periodic maintenance tasks.
    ///
    /// This function is called synchronously on the server tick loop to check
    /// if it is time to save player data.
    pub fn tick(&self, server: &Server) {
        let now = Instant::now();

        // Only save players periodically based on save_interval
        let last_save = self.last_save.load();
        let should_save = now.duration_since(last_save) >= self.save_interval;

        if should_save && self.storage.is_save_enabled() {
            self.last_save.store(now);
            // Snapshot all online players periodically across all worlds
            let mut snapshots = Vec::new();
            for world in server.worlds.load().iter() {
                for player in world.players.load().iter() {
                    if !player.client.should_persist_player_data() {
                        continue;
                    }
                    snapshots.push(self.snapshot_player(player));
                }
            }

            if snapshots.is_empty() {
                return;
            }

            let storage = self.storage.clone();
            // The tick runs on a simulation thread with no Tokio context, so use the
            // server's runtime handle instead of `tokio::task::spawn_blocking`.
            let saved_generations = self.saved_generations.clone();
            server.runtime.spawn_blocking(move || {
                for snapshot in snapshots {
                    let uuid = snapshot.uuid;
                    if let Err(e) = save_snapshot(&storage, &saved_generations, snapshot) {
                        error!("Failed to save player data for {uuid}: {e}");
                    }
                }
                debug!("Periodic player data save completed");
            });
        }
    }

    /// Saves all players' data immediately.
    ///
    /// This function immediately saves all online players' data to disk.
    /// Useful for server shutdown or backup operations.
    pub fn save_all_players(&self, server: &Server) -> Result<(), PlayerDataError> {
        let mut total_players = 0;

        // Save players from all worlds
        for world in server.worlds.load().iter() {
            for player in world
                .players
                .load()
                .iter()
                .filter(|player| player.client.should_persist_player_data())
            {
                self.extract_data_and_save_player(player)?;
                total_players += 1;
            }
        }

        debug!("Saved data for {total_players} online players");
        Ok(())
    }

    /// Loads player data and applies it to a player.
    ///
    /// This function loads a player's data and applies it to their Player instance.
    /// For new players, it creates default data without errors.
    ///
    /// # Arguments
    ///
    /// * `player` - The player to load data for and apply to.
    ///
    /// # Returns
    ///
    /// A Result indicating success or the error that occurred.
    pub fn load_data(&self, uuid: &uuid::Uuid) -> Result<Option<NbtCompound>, PlayerDataError> {
        let result = self.storage.load_player_data(uuid);

        match result {
            Ok((should_load, data)) => {
                if !should_load {
                    // No data to load, continue with default data
                    return Ok(None);
                }
                Ok(Some(data))
            }
            Err(e) => {
                if self.storage.is_save_enabled() {
                    // Only log as error if player data saving is enabled
                    error!("Error loading player data for {uuid}: {e}");
                } else {
                    // Otherwise just log as info since it's expected
                    debug!("Not loading player data for {uuid} (saving disabled)");
                }
                // Continue with default data even if there's an error
                Ok(None)
            }
        }
    }

    /// Extracts and saves data from a player.
    ///
    /// This function extracts NBT data from a player and saves it to disk.
    ///
    /// # Arguments
    ///
    /// * `player` - The player to extract and save data for.
    ///
    /// # Returns
    ///
    /// A Result indicating success or the error that occurred.
    pub fn extract_data_and_save_player(&self, player: &Player) -> Result<(), PlayerDataError> {
        if !self.storage.is_save_enabled() || !player.client.should_persist_player_data() {
            return Ok(());
        }

        save_snapshot(
            &self.storage,
            &self.saved_generations,
            self.snapshot_player(player),
        )
    }

    fn snapshot_player(&self, player: &Player) -> PlayerDataSnapshot {
        // Taken before reading the player, so a capture that overlaps a later one (such as a
        // periodic save still reading a player who is disconnecting) ranks older.
        let generation = self.next_generation.fetch_add(1, Ordering::AcqRel);
        let mut nbt = NbtCompound::new();
        player.write_nbt(&mut nbt);
        PlayerDataSnapshot {
            uuid: player.gameprofile.id,
            generation,
            nbt,
        }
    }
}

/// Writes a snapshot unless a newer snapshot of the same player was already written.
fn save_snapshot(
    storage: &PlayerDataStorage,
    saved_generations: &Mutex<FxHashMap<Uuid, u64>>,
    snapshot: PlayerDataSnapshot,
) -> Result<(), PlayerDataError> {
    let mut saved = saved_generations
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if saved
        .get(&snapshot.uuid)
        .is_some_and(|&generation| generation > snapshot.generation)
    {
        debug!(
            "Skipped an outdated player data snapshot for {}",
            snapshot.uuid
        );
        return Ok(());
    }
    storage.save_player_data(&snapshot.uuid, snapshot.nbt)?;
    saved.insert(snapshot.uuid, snapshot.generation);
    Ok(())
}

/// Slots of an offline inventory: 36 main slots, then boots, leggings, chest plate, helmet, offhand.
pub const OFFLINE_INVENTORY_SIZE: usize = 41;
/// Slots of an offline ender chest.
pub const OFFLINE_ENDER_CHEST_SIZE: usize = 27;

/// Vanilla `Slot` byte of the equipment entries in the `Inventory` list.
const EQUIPMENT_SLOTS: [(&str, i8); 5] = [
    ("feet", 100),
    ("legs", 101),
    ("chest", 102),
    ("head", 103),
    ("offhand", -106),
];

impl ServerPlayerData {
    /// Reads the saved inventory of a player that is not online.
    pub fn load_offline_inventory(&self, uuid: &uuid::Uuid) -> Option<Vec<ItemStack>> {
        let data = self.load_data(uuid).ok().flatten()?;
        let mut items = vec![ItemStack::EMPTY.clone(); OFFLINE_INVENTORY_SIZE];
        for tag in data.get_list("Inventory")? {
            let Some(compound) = tag.extract_compound() else {
                continue;
            };
            let Some(slot) = compound.get_byte("Slot") else {
                continue;
            };
            let index = match slot {
                0..=35 => slot as usize,
                100 => 36,
                101 => 37,
                102 => 38,
                103 => 39,
                -106 => 40,
                _ => continue,
            };
            if let Some(stack) = ItemStack::read_item_stack(compound) {
                items[index] = stack;
            }
        }
        Some(items)
    }

    /// Reads the saved ender chest of a player that is not online.
    pub fn load_offline_ender_chest(&self, uuid: &uuid::Uuid) -> Option<Vec<ItemStack>> {
        let data = self.load_data(uuid).ok().flatten()?;
        let mut items = vec![ItemStack::EMPTY.clone(); OFFLINE_ENDER_CHEST_SIZE];
        for tag in data.get_list("EnderItems")? {
            let Some(compound) = tag.extract_compound() else {
                continue;
            };
            let Some(slot) = compound.get_byte("Slot") else {
                continue;
            };
            if let Some(stack) = ItemStack::read_item_stack(compound)
                && let Some(entry) = usize::try_from(slot)
                    .ok()
                    .and_then(|slot| items.get_mut(slot))
            {
                *entry = stack;
            }
        }
        Some(items)
    }

    /// Replaces the saved inventory of a player that is not online.
    pub fn save_offline_inventory(
        &self,
        uuid: &uuid::Uuid,
        items: &[ItemStack],
    ) -> Result<(), PlayerDataError> {
        let mut data = self
            .load_data(uuid)?
            .ok_or_else(|| PlayerDataError::Nbt("no saved data for this player".to_string()))?;
        let mut list = Vec::new();
        let mut equipment = NbtCompound::new();
        for (index, stack) in items.iter().take(OFFLINE_INVENTORY_SIZE).enumerate() {
            let Some(mut compound) = stack.to_nbt() else {
                continue;
            };
            let slot = if index < 36 {
                index as i8
            } else {
                let (name, slot) = EQUIPMENT_SLOTS[index - 36];
                equipment.put_compound(name, compound.clone());
                slot
            };
            compound.put_byte("Slot", slot);
            list.push(NbtTag::Compound(compound));
        }
        data.put_compound("equipment", equipment);
        data.put("Inventory", NbtTag::List(list));
        self.storage.save_player_data(uuid, data)
    }

    /// Replaces the saved ender chest of a player that is not online.
    pub fn save_offline_ender_chest(
        &self,
        uuid: &uuid::Uuid,
        items: &[ItemStack],
    ) -> Result<(), PlayerDataError> {
        let mut data = self
            .load_data(uuid)?
            .ok_or_else(|| PlayerDataError::Nbt("no saved data for this player".to_string()))?;
        let mut list = Vec::new();
        for (index, stack) in items.iter().take(OFFLINE_ENDER_CHEST_SIZE).enumerate() {
            if let Some(mut compound) = stack.to_nbt() {
                compound.put_byte("Slot", index as i8);
                list.push(NbtTag::Compound(compound));
            }
        }
        data.put("EnderItems", NbtTag::List(list));
        self.storage.save_player_data(uuid, data)
    }
}

#[cfg(test)]
mod test {
    use crate::data::player_server::ServerPlayerData;
    use pumpkin_nbt::compound::NbtCompound;
    use pumpkin_world::data::player_data::PlayerDataStorage;
    use std::time::Duration;
    use std::time::Instant;
    use tempfile::tempdir;
    use uuid::Uuid;

    #[tokio::test]
    async fn player_data_storage_new() {
        // Create a temporary directory for testing
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path.clone(), true);

        assert_eq!(storage.get_data_path().as_path(), path.as_path());
        // Note: save_enabled might be configured differently in your actual code
    }

    #[tokio::test]
    async fn player_data_storage_get_player_data_path() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path.clone(), true);

        let uuid = Uuid::new_v4();
        let expected_path = path.join(format!("{uuid}.dat"));

        assert_eq!(storage.get_player_data_path(&uuid), expected_path);
    }

    #[tokio::test]
    async fn player_data_storage_save_and_load() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path, true); // Ensure saving is enabled for this test

        let uuid = Uuid::new_v4();

        // Create test data
        let mut nbt = NbtCompound::new();
        nbt.put_string("TestKey", "TestValue".to_string());
        nbt.put_int("TestInt", 42);

        // Save the data
        storage.save_player_data(&uuid, nbt).unwrap();

        // Load the data
        let (load_success, loaded_nbt) = storage.load_player_data(&uuid).unwrap();

        assert!(load_success);
        assert_eq!(loaded_nbt.get_string("TestKey").unwrap(), "TestValue");
        assert_eq!(loaded_nbt.get_int("TestInt").unwrap(), 42);
    }

    #[tokio::test]
    async fn player_data_storage_load_nonexistent() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path, true); // Ensure saving is enabled for this test

        let uuid = Uuid::new_v4();

        // Try to load non-existent data
        let (load_success, empty_nbt) = storage.load_player_data(&uuid).unwrap();

        assert!(!load_success);
        assert_eq!(empty_nbt.child_tags.len(), 0);
    }

    #[tokio::test]
    async fn player_data_storage_disabled() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path, false);

        let uuid = Uuid::new_v4();
        let mut nbt = NbtCompound::new();
        nbt.put_string("TestKey", "TestValue".to_string());

        // Save should succeed but do nothing
        let save_result = storage.save_player_data(&uuid, nbt);
        assert!(save_result.is_ok());

        // Load should return empty data
        let (load_success, empty_nbt) = storage.load_player_data(&uuid).unwrap();
        assert!(!load_success);
        assert_eq!(empty_nbt.child_tags.len(), 0);
    }

    #[tokio::test]
    async fn server_player_data_new() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();
        let save_interval = Duration::from_mins(5);

        let player_data = ServerPlayerData::new(path, save_interval, true);

        assert_eq!(player_data.save_interval, save_interval);
        assert!(
            Instant::now().duration_since(player_data.last_save.load()) < Duration::from_secs(1)
        );
    }

    #[tokio::test]
    async fn player_data_file_structure() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let uuid = Uuid::new_v4();
        let storage = PlayerDataStorage::new(path, true);

        // Create and save player data
        let mut nbt = NbtCompound::new();
        nbt.put_string("name", "TestPlayer".to_string());
        nbt.put_int("level", 42);
        storage.save_player_data(&uuid, nbt).unwrap();

        // Verify the file exists
        let player_data_path = storage.get_player_data_path(&uuid);
        assert!(player_data_path.exists());

        // Load it again and verify content
        let (success, loaded_data) = storage.load_player_data(&uuid).unwrap();
        assert!(success);
        assert_eq!(loaded_data.get_string("name").unwrap(), "TestPlayer");
        assert_eq!(loaded_data.get_int("level").unwrap(), 42);
    }
}
