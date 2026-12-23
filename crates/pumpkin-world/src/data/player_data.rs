use pumpkin_nbt::compound::NbtCompound;
use std::fs::{self, File, create_dir_all};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, error, warn};
use uuid::Uuid;

/// Manages the storage and retrieval of player data from disk and memory cache.
///
/// This struct provides functions to load and save player data to/from NBT files,
/// with a memory cache to handle player disconnections temporarily.
pub struct PlayerDataStorage {
    /// Path to the directory where player data is stored
    data_path: PathBuf,
    /// Whether player data saving is enabled
    save_enabled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum PlayerDataError {
    #[error("IO error: {0}")]
    Io(#[from] io::Error),
    #[error("NBT error: {0}")]
    Nbt(String),
}

impl PlayerDataStorage {
    /// Creates a new `PlayerDataStorage` with the specified data path and cache expiration time.
    pub fn new(data_path: impl Into<PathBuf>, enabled: bool) -> Self {
        let path = data_path.into();
        if !path.exists()
            && let Err(e) = create_dir_all(&path)
        {
            error!(
                "Failed to create player data directory at {}: {e}",
                path.display()
            );
        }

        Self {
            data_path: path,
            save_enabled: enabled,
        }
    }

    #[must_use]
    pub const fn get_data_path(&self) -> &PathBuf {
        &self.data_path
    }

    #[must_use]
    pub const fn is_save_enabled(&self) -> bool {
        self.save_enabled
    }

    pub const fn set_save_enabled(&mut self, enabled: bool) {
        self.save_enabled = enabled;
    }

    /// Returns the path for a player's data file based on their UUID.
    #[must_use]
    pub fn get_player_data_path(&self, uuid: &Uuid) -> PathBuf {
        self.get_data_path().join(format!("{uuid}.dat"))
    }

    /// The copy of the previous save, like vanilla's `<uuid>.dat_old`.
    fn get_player_data_backup_path(&self, uuid: &Uuid) -> PathBuf {
        self.get_data_path().join(format!("{uuid}.dat_old"))
    }

    /// Loads a player's data file, falling back to the copy of the previous save when the data
    /// file is missing or unreadable.
    ///
    /// Returns whether data was found, and the data.
    pub fn load_player_data(&self, uuid: &Uuid) -> Result<(bool, NbtCompound), PlayerDataError> {
        // If player data saving is disabled, return empty data
        if !self.is_save_enabled() {
            return Ok((false, NbtCompound::new()));
        }

        let data_error = match read_player_data_file(&self.get_player_data_path(uuid)) {
            Ok(Some(nbt)) => {
                debug!("Loaded player data for {uuid} from disk");
                return Ok((true, nbt));
            }
            Ok(None) => None,
            Err(e) => {
                error!("Failed to read player data for {uuid}: {e}");
                if matches!(e, PlayerDataError::Nbt(_)) {
                    self.set_corrupted_data_aside(uuid);
                }
                Some(e)
            }
        };

        match read_player_data_file(&self.get_player_data_backup_path(uuid)) {
            Ok(Some(nbt)) => {
                warn!("Loaded player data for {uuid} from the previous save");
                Ok((true, nbt))
            }
            Ok(None) => data_error.map_or_else(
                || {
                    debug!("No player data file found for {uuid}");
                    Ok((false, NbtCompound::new()))
                },
                Err,
            ),
            Err(e) => {
                error!("Failed to read previous player data for {uuid}: {e}");
                Err(e)
            }
        }
    }

    /// Keeps an unreadable data file under another name, so the next save cannot move it over
    /// `<uuid>.dat_old`.
    fn set_corrupted_data_aside(&self, uuid: &Uuid) {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let corrupted = self
            .get_data_path()
            .join(format!("{uuid}_corrupted_{seconds}.dat"));
        if let Err(e) = fs::rename(self.get_player_data_path(uuid), corrupted) {
            error!("Failed to set corrupted player data aside for {uuid}: {e}");
        }
    }

    /// Saves a player's data file, keeping the previous file as `<uuid>.dat_old`.
    ///
    /// Like vanilla `PlayerDataStorage.save`, the data goes to a temporary file first, so a
    /// failed or interrupted save leaves the previous data readable.
    pub fn save_player_data(&self, uuid: &Uuid, data: NbtCompound) -> Result<(), PlayerDataError> {
        // Skip saving if disabled in config
        if !self.is_save_enabled() {
            return Ok(());
        }

        if let Err(e) = self.write_player_data_file(uuid, data) {
            error!("Failed to save player data for {uuid}: {e}");
            return Err(e);
        }
        debug!("Saved player data for {uuid} to disk");
        Ok(())
    }

    fn write_player_data_file(
        &self,
        uuid: &Uuid,
        data: NbtCompound,
    ) -> Result<(), PlayerDataError> {
        create_dir_all(self.get_data_path())?;

        let mut bytes = Vec::new();
        pumpkin_nbt::nbt_compress::write_gzip_compound_tag(data, &mut bytes)
            .map_err(|e| PlayerDataError::Nbt(e.to_string()))?;

        let new_path = self.get_data_path().join(format!("{uuid}.dat_new"));
        let mut file = File::create(&new_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);

        let path = self.get_player_data_path(uuid);
        match fs::rename(&path, self.get_player_data_backup_path(uuid)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        fs::rename(&new_path, &path)?;
        Ok(())
    }
}

/// Reads one data file, `None` when it doesn't exist.
fn read_player_data_file(path: &Path) -> Result<Option<NbtCompound>, PlayerDataError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    pumpkin_nbt::nbt_compress::read_gzip_compound_tag(file)
        .map(Some)
        .map_err(|e| PlayerDataError::Nbt(e.to_string()))
}
