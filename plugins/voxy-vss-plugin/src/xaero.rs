//! Server side of MapSyncer (RuoChennn's "MapSyncer for Xaero's World Map", protocol 777 on
//! 26.3) so that clients with that mod get Xaero world map regions of terrain the server already
//! has, without walking there first.
//!
//! The server renders Xaero `region.xaero` files itself: a surface scan of every chunk it sees
//! (loaded near players, or read by the LOD pre-generation), kept per region on disk and
//! served as the zip the mod expects. The wire formats and the region file layout follow
//! MapSyncer's `XaeroBinaryWriter`, `SyncRequestWireCodec` and `FabricPayloadAdapters`.
//!
//! Limits: overworld and end only (the nether roof would need Xaero's cave mode), no light
//! shading (surface light is always 15), water is the only overlay, and block colours come from
//! the client.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use pumpkin_plugin_api::{
    Context, Server,
    events::{
        EventHandler, EventPriority, EventRef, PlayerCustomPayloadEvent, PlayerJoinEvent,
        PlayerLeaveEvent, ServerTickEndEvent,
    },
    player::Player,
    wit::pumpkin::plugin::{biomes::Biome, world::block_state_to_info},
    world::Chunk,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

pub const SYNC_REQUEST: &str = "mapsyncer:sync_request";
const SYNC_RESPONSE: &str = "mapsyncer:sync_response";
const SYNC_PROGRESS: &str = "mapsyncer:sync_progress";
const SERVER_INSTALLED: &str = "mapsyncer:server_installed";
const REGISTER: &str = "minecraft:register";

const MAPSYNCER_VERSION: &str = "1.0.4";
/// `ChunkMapData.MAX_PAYLOAD_BYTES`.
const PART_BYTES: usize = 28_000;
const MAX_REGION_PARTS: usize = 600;
const MAX_REQUEST_PARTS: i32 = 512;
const MAX_REQUEST_ENTRIES: usize = 50_000;
const MAX_ENTRIES_PER_PART: i32 = 2048;
const MAX_STRING: usize = 512;
const UPDATE_MODE_DISABLED: u8 = 0;
const DEFAULT_HASH: &str = "00000000";

const FORMAT_MAJOR: i32 = 6;
const FORMAT_MINOR: i32 = 8;
const REGION_CHUNKS: usize = 32;
const TILE_CHUNK_SIDE: usize = 8;
const TILES_PER_TILE_CHUNK: usize = 4;
const SURFACE_LIGHT: i32 = 15;
const MAX_LOADED_REGIONS: usize = 48;
const MAX_WATER_OPACITY: u8 = 15;
const TICKS_PER_SECOND: u64 = 20;
const BACKFILL_SCAN_PER_TICK: usize = 2000;
const BACKFILL_POLL_PER_TICK: usize = 32;
const BACKFILL_TIMEOUT_TICKS: u64 = 1200;
const BACKFILL_DONE_FILE: &str = "backfill.done";
/// A tick this long means the server is busy, so no more chunks are loaded for the backfill.
const BUSY_TICK: std::time::Duration = std::time::Duration::from_millis(60);

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct XaeroConfig {
    /// Serves Xaero's World Map data to clients that have the MapSyncer mod.
    pub enabled: bool,
    /// Folder name the mod saves the map under on the client; empty keeps it per address.
    pub server_name: String,
    /// The id of Xaero's `xaeromap.txt`, 0 when the server has none.
    pub world_id: i32,
    /// Regions (512 blocks) around the player that a sync covers.
    pub radius_regions: i32,
    /// Chunks around a player that are scanned for the map.
    pub capture_radius_chunks: i32,
    pub capture_chunks_per_tick: usize,
    /// How long a scanned chunk is left alone before a player nearby has it scanned again.
    pub recapture_seconds: u64,
    pub regions_per_tick: usize,
    pub max_packet_bytes: usize,
    pub flush_interval_seconds: u64,
    pub auto_sync_interval_minutes: i32,
    /// Lists the sync channel the way a Fabric client needs to be allowed to send on it.
    pub send_channel_register: bool,
    /// Renders every column the LOD cache already holds into the map once, in the background.
    pub backfill: bool,
    pub backfill_chunks_per_tick: usize,
    pub backfill_in_flight: usize,
}

impl Default for XaeroConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            server_name: String::new(),
            world_id: 0,
            radius_regions: 24,
            capture_radius_chunks: 16,
            capture_chunks_per_tick: 4,
            recapture_seconds: 300,
            regions_per_tick: 2,
            max_packet_bytes: 200_000,
            flush_interval_seconds: 30,
            auto_sync_interval_minutes: 30,
            send_channel_register: true,
            backfill: true,
            backfill_chunks_per_tick: 4,
            backfill_in_flight: 32,
        }
    }
}

impl XaeroConfig {
    pub fn sanitized(self) -> Self {
        Self {
            radius_regions: self.radius_regions.clamp(1, 128),
            capture_radius_chunks: self.capture_radius_chunks.clamp(2, 64),
            capture_chunks_per_tick: self.capture_chunks_per_tick.clamp(1, 64),
            regions_per_tick: self.regions_per_tick.clamp(1, 16),
            backfill_chunks_per_tick: self.backfill_chunks_per_tick.clamp(1, 32),
            backfill_in_flight: self.backfill_in_flight.clamp(1, 256),
            max_packet_bytes: self.max_packet_bytes.clamp(PART_BYTES, 900_000),
            flush_interval_seconds: self.flush_interval_seconds.clamp(5, 3600),
            ..self
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Bytes
// ---------------------------------------------------------------------------------------------

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    const fn left(&self) -> usize {
        self.data.len() - self.at
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let bytes = self.data.get(self.at..self.at.checked_add(count)?)?;
        self.at += count;
        Some(bytes)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn bool(&mut self) -> Option<bool> {
        self.u8().map(|byte| byte != 0)
    }

    fn i32(&mut self) -> Option<i32> {
        self.take(4)
            .map(|bytes| i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn i64(&mut self) -> Option<i64> {
        self.take(8).map(|bytes| {
            let mut array = [0_u8; 8];
            array.copy_from_slice(bytes);
            i64::from_be_bytes(array)
        })
    }

    fn varint(&mut self) -> Option<usize> {
        let mut result = 0_u32;
        for shift in (0..35).step_by(7) {
            let byte = self.u8()?;
            result |= u32::from(byte & 0x7f).checked_shl(shift)?;
            if byte & 0x80 == 0 {
                return Some(result as usize);
            }
        }
        None
    }

    fn utf(&mut self, max: usize) -> Option<String> {
        let length = self.varint()?;
        if length > max * 3 {
            return None;
        }
        let text = String::from_utf8(self.take(length)?.to_vec()).ok()?;
        (text.chars().count() <= max).then_some(text)
    }
}

fn put_varint(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_utf(out: &mut Vec<u8>, text: &str) {
    put_varint(out, text.len());
    out.extend_from_slice(text.as_bytes());
}

/// Java's `DataOutputStream.writeUTF` for the names in a region file, which are plain ASCII.
fn put_java_utf(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&u16::try_from(text.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(text.as_bytes());
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

// ---------------------------------------------------------------------------------------------
// Dimensions and palettes
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Dim {
    Overworld,
    End,
}

impl Dim {
    pub fn from_dimension(dimension: &str) -> Option<Self> {
        match dimension {
            "minecraft:overworld" => Some(Self::Overworld),
            "minecraft:the_end" => Some(Self::End),
            _ => None,
        }
    }

    /// Xaero's folder name for the dimension.
    const fn folder(self) -> &'static str {
        match self {
            Self::Overworld => "null",
            Self::End => "DIM1",
        }
    }

    fn from_xaero(name: &str) -> Option<Self> {
        match name {
            "null" | "minecraft:overworld" => Some(Self::Overworld),
            "DIM1" | "minecraft:the_end" => Some(Self::End),
            _ => None,
        }
    }

    const ALL: [Self; 2] = [Self::Overworld, Self::End];
}

type StateKey = (String, Vec<(String, String)>);

/// Block states and biomes used by stored tiles, by index. State 0 is air.
struct Palettes {
    states: Vec<StateKey>,
    grass: Vec<bool>,
    state_ids: HashMap<StateKey, u16>,
    biomes: Vec<String>,
    biome_ids: HashMap<String, u16>,
    classes: HashMap<u16, Class>,
}

#[derive(Clone, Copy)]
enum Class {
    Skip,
    Water,
    /// Seagrass and kelp: water above the seabed that is not drawn as the surface.
    WaterPlant,
    Block(u16),
}

impl Palettes {
    fn new() -> Self {
        let mut palettes = Self {
            states: Vec::new(),
            grass: Vec::new(),
            state_ids: HashMap::new(),
            biomes: Vec::new(),
            biome_ids: HashMap::new(),
            classes: HashMap::new(),
        };
        palettes.state(("minecraft:air".to_string(), Vec::new()));
        palettes
    }

    fn state(&mut self, key: StateKey) -> u16 {
        if let Some(id) = self.state_ids.get(&key) {
            return *id;
        }
        let id = u16::try_from(self.states.len()).unwrap_or(u16::MAX);
        self.grass.push(key.0 == "minecraft:grass_block");
        self.states.push(key.clone());
        self.state_ids.insert(key, id);
        id
    }

    fn biome(&mut self, name: &str) -> u16 {
        if let Some(id) = self.biome_ids.get(name) {
            return *id;
        }
        let id = u16::try_from(self.biomes.len()).unwrap_or(u16::MAX);
        self.biomes.push(name.to_string());
        self.biome_ids.insert(name.to_string(), id);
        id
    }

    fn classify(&mut self, id: u16) -> Class {
        if id == 0 {
            return Class::Skip;
        }
        if let Some(class) = self.classes.get(&id) {
            return *class;
        }
        let class = match block_state_to_info(id) {
            None => Class::Skip,
            Some(info) => {
                let name = info.name.as_str();
                let bare = name.strip_prefix("minecraft:").unwrap_or(name);
                match bare {
                    "air" | "cave_air" | "void_air" | "light" | "barrier" | "structure_void" => {
                        Class::Skip
                    }
                    "water" | "bubble_column" => Class::Water,
                    "seagrass" | "tall_seagrass" | "kelp" | "kelp_plant" => Class::WaterPlant,
                    _ => {
                        let mut properties = info.properties;
                        properties.sort();
                        Class::Block(self.state((info.name, properties)))
                    }
                }
            }
        };
        self.classes.insert(id, class);
        class
    }
}

// ---------------------------------------------------------------------------------------------
// Tiles
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Pix {
    state: u16,
    /// Biome index plus one, 0 for none.
    biome: u16,
    height: i16,
    top: i16,
    water: u8,
}

type Tile = Vec<Pix>;

fn biome_name(biome: Biome) -> String {
    let debug = format!("{biome:?}");
    let mut name = String::from("minecraft:");
    for (index, c) in debug.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if index > 0 {
                name.push('_');
            }
            name.push(c.to_ascii_lowercase());
        } else {
            name.push(c);
        }
    }
    name
}

fn render_tile(chunk: &Chunk, palettes: &mut Palettes) -> Option<Tile> {
    let (low, high) = chunk.get_section_y_range();
    let mut sections = Vec::new();
    for section_y in (low..=high).rev() {
        let ids = chunk.get_block_state_ids(section_y);
        if ids.len() != 4096 {
            return None;
        }
        sections.push((section_y, ids));
    }
    let mut biomes: Vec<Option<Vec<u16>>> = vec![None; sections.len()];
    let mut tile = Vec::with_capacity(256);
    let floor = i16::try_from(low * 16).unwrap_or(i16::MIN);
    for x in 0..16_usize {
        for z in 0..16_usize {
            let mut water = 0_u8;
            let mut top: Option<i16> = None;
            let mut found = None;
            'scan: for (index, (section_y, ids)) in sections.iter().enumerate() {
                for ly in (0..16_usize).rev() {
                    let id = ids[ly * 256 + z * 16 + x];
                    let y = i16::try_from(section_y * 16 + ly as i32).unwrap_or(i16::MAX);
                    match palettes.classify(id) {
                        Class::Skip => {}
                        Class::Water | Class::WaterPlant => {
                            water = water.saturating_add(1);
                            top.get_or_insert(y);
                        }
                        Class::Block(state) => {
                            found = Some((state, y, index, ly));
                            break 'scan;
                        }
                    }
                }
            }
            let Some((state, y, index, ly)) = found else {
                tile.push(Pix {
                    state: 0,
                    biome: 0,
                    height: floor,
                    top: floor,
                    water: 0,
                });
                continue;
            };
            if biomes[index].is_none() {
                let list = chunk.get_biomes(sections[index].0);
                biomes[index] = Some(if list.len() == 64 {
                    list.into_iter()
                        .map(|biome| palettes.biome(&biome_name(biome)) + 1)
                        .collect()
                } else {
                    vec![0; 64]
                });
            }
            let biome = biomes[index]
                .as_ref()
                .map_or(0, |list| list[(ly >> 2) * 16 + (z >> 2) * 4 + (x >> 2)]);
            tile.push(Pix {
                state,
                biome,
                height: y,
                top: top.unwrap_or(y),
                water,
            });
        }
    }
    Some(tile)
}

// ---------------------------------------------------------------------------------------------
// Region file (what Xaero reads)
// ---------------------------------------------------------------------------------------------

fn encode_height(height: i32) -> i32 {
    (height & 0xFF) << 12 | ((height >> 8) & 0xF) << 25
}

struct XaeroWriter<'a> {
    out: Vec<u8>,
    palettes: &'a Palettes,
    block_palette: HashMap<u16, i32>,
    biome_palette: HashMap<u16, i32>,
}

impl XaeroWriter<'_> {
    fn block_state(&mut self, state: u16) {
        if let Some(index) = self.block_palette.get(&state) {
            self.out.extend_from_slice(&index.to_be_bytes());
            return;
        }
        let (name, properties) = &self.palettes.states[usize::from(state)];
        self.out.push(10);
        self.out.extend_from_slice(&0_u16.to_be_bytes());
        self.out.push(8);
        put_java_utf(&mut self.out, "Name");
        put_java_utf(&mut self.out, name);
        if !properties.is_empty() {
            self.out.push(10);
            put_java_utf(&mut self.out, "Properties");
            for (key, value) in properties {
                self.out.push(8);
                put_java_utf(&mut self.out, key);
                put_java_utf(&mut self.out, value);
            }
            self.out.push(0);
        }
        self.out.push(0);
        let index = i32::try_from(self.block_palette.len()).unwrap_or(0);
        self.block_palette.insert(state, index);
    }

    fn biome(&mut self, biome: u16) {
        let id = biome - 1;
        if let Some(index) = self.biome_palette.get(&id) {
            self.out.extend_from_slice(&index.to_be_bytes());
            return;
        }
        put_java_utf(&mut self.out, &self.palettes.biomes[usize::from(id)]);
        let index = i32::try_from(self.biome_palette.len()).unwrap_or(0);
        self.biome_palette.insert(id, index);
    }

    /// `XaeroBinaryWriter.writePixel` and `writeEmptyPixel`.
    fn pixel(&mut self, pix: Pix) {
        let empty = pix.state == 0;
        let grass = self.palettes.grass[usize::from(pix.state)];
        let top_differs = !empty && pix.top != pix.height;
        let overlay = !empty && pix.water > 0;
        let mut params = 0_i32;
        if empty || !grass {
            params |= 1;
        }
        if overlay {
            params |= 2;
        }
        params |= SURFACE_LIGHT << 8;
        params |= encode_height(i32::from(pix.height));
        if pix.biome != 0 {
            params |= 0x10_0000;
        }
        if top_differs {
            params |= 0x100_0000;
        }
        if (empty || !grass) && !self.block_palette.contains_key(&pix.state) {
            params |= 0x20_0000;
        }
        if pix.biome != 0 && !self.biome_palette.contains_key(&(pix.biome - 1)) {
            params |= 0x40_0000;
        }
        self.out.extend_from_slice(&params.to_be_bytes());
        if empty || !grass {
            self.block_state(pix.state);
        }
        if top_differs {
            self.out.push((pix.top & 0xFF) as u8);
        }
        if overlay {
            self.out.push(1);
            // A water overlay: no block state, the light and how much of it the water takes.
            let overlay_params =
                (SURFACE_LIGHT << 4) | (i32::from(pix.water.min(MAX_WATER_OPACITY)) << 11);
            self.out.extend_from_slice(&overlay_params.to_be_bytes());
        }
        if pix.biome != 0 {
            self.biome(pix.biome);
        }
    }
}

fn encode_region(tiles: &[Option<Tile>], palettes: &Palettes) -> Vec<u8> {
    let mut writer = XaeroWriter {
        out: vec![0xFF],
        palettes,
        block_palette: HashMap::new(),
        biome_palette: HashMap::new(),
    };
    writer
        .out
        .extend_from_slice(&((FORMAT_MAJOR << 16) | FORMAT_MINOR).to_be_bytes());
    for tile_chunk_x in 0..TILE_CHUNK_SIDE {
        for tile_chunk_z in 0..TILE_CHUNK_SIDE {
            writer.out.push(((tile_chunk_x << 4) | tile_chunk_z) as u8);
            for tile_i in 0..TILES_PER_TILE_CHUNK {
                for tile_j in 0..TILES_PER_TILE_CHUNK {
                    let chunk_x = tile_chunk_x * TILES_PER_TILE_CHUNK + tile_i;
                    let chunk_z = tile_chunk_z * TILES_PER_TILE_CHUNK + tile_j;
                    let Some(tile) = &tiles[chunk_x * REGION_CHUNKS + chunk_z] else {
                        writer.out.extend_from_slice(&(-1_i32).to_be_bytes());
                        continue;
                    };
                    for pix in tile {
                        writer.pixel(*pix);
                    }
                    writer.out.push(1);
                    writer.out.extend_from_slice(&i32::MAX.to_be_bytes());
                    writer.out.push(0);
                }
            }
        }
    }
    writer.out
}

/// A zip with the one `region.xaero` entry, deflated.
fn zip_region(data: &[u8]) -> Vec<u8> {
    const NAME: &[u8] = b"region.xaero";
    let compressed = miniz_oxide::deflate::compress_to_vec(data, 6);
    let crc = crc32fast::hash(data);
    let size = u32::try_from(data.len()).unwrap_or(u32::MAX);
    let packed = u32::try_from(compressed.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(compressed.len() + 200);
    out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
    out.extend_from_slice(&20_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&8_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0x21_u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&packed.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&(NAME.len() as u16).to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(NAME);
    out.extend_from_slice(&compressed);
    let directory = out.len();
    out.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
    out.extend_from_slice(&20_u16.to_le_bytes());
    out.extend_from_slice(&20_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&8_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0x21_u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&packed.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&(NAME.len() as u16).to_le_bytes());
    out.extend_from_slice(&[0; 12]);
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(NAME);
    let directory_size = u32::try_from(out.len() - directory).unwrap_or(0);
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&directory_size.to_le_bytes());
    out.extend_from_slice(&u32::try_from(directory).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------------------------
// Stored regions
// ---------------------------------------------------------------------------------------------

type RegionKey = (Dim, i32, i32);

struct Region {
    tiles: Vec<Option<Tile>>,
    modified: i64,
    zip: Option<(Vec<u8>, String)>,
    dirty: bool,
    used: u64,
}

impl Region {
    fn empty() -> Self {
        Self {
            tiles: vec![None; REGION_CHUNKS * REGION_CHUNKS],
            modified: 0,
            zip: None,
            dirty: false,
            used: 0,
        }
    }
}

fn region_path(dir: &Path, (dim, x, z): RegionKey) -> PathBuf {
    dir.join(dim.folder()).join(format!("{x}_{z}.bin"))
}

fn save_region(dir: &Path, key: RegionKey, region: &Region, palettes: &Palettes) {
    let mut used_states: Vec<u16> = Vec::new();
    let mut used_biomes: Vec<u16> = Vec::new();
    let mut state_map: HashMap<u16, u16> = HashMap::new();
    let mut biome_map: HashMap<u16, u16> = HashMap::new();
    let mut body = Vec::new();
    for tile in &region.tiles {
        let Some(tile) = tile else {
            body.push(0);
            continue;
        };
        body.push(1);
        for pix in tile {
            let state = *state_map.entry(pix.state).or_insert_with(|| {
                used_states.push(pix.state);
                u16::try_from(used_states.len() - 1).unwrap_or(0)
            });
            let biome = if pix.biome == 0 {
                0
            } else {
                *biome_map.entry(pix.biome - 1).or_insert_with(|| {
                    used_biomes.push(pix.biome - 1);
                    u16::try_from(used_biomes.len()).unwrap_or(0)
                })
            };
            body.extend_from_slice(&state.to_le_bytes());
            body.extend_from_slice(&biome.to_le_bytes());
            body.extend_from_slice(&pix.height.to_le_bytes());
            body.extend_from_slice(&pix.top.to_le_bytes());
            body.push(pix.water);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(&region.modified.to_le_bytes());
    out.extend_from_slice(&u32::try_from(used_states.len()).unwrap_or(0).to_le_bytes());
    for state in &used_states {
        let (name, properties) = &palettes.states[usize::from(*state)];
        put_utf(&mut out, name);
        put_varint(&mut out, properties.len());
        for (key, value) in properties {
            put_utf(&mut out, key);
            put_utf(&mut out, value);
        }
    }
    out.extend_from_slice(&u32::try_from(used_biomes.len()).unwrap_or(0).to_le_bytes());
    for biome in &used_biomes {
        put_utf(&mut out, &palettes.biomes[usize::from(*biome)]);
    }
    out.extend_from_slice(&body);
    let packed = miniz_oxide::deflate::compress_to_vec(&out, 4);
    let path = region_path(dir, key);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let temporary = path.with_extension("tmp");
    if fs::write(&temporary, packed)
        .and_then(|()| fs::rename(&temporary, &path))
        .is_err()
    {
        warn!(path = %path.display(), "Could not save a Xaero region");
    }
}

fn load_region(dir: &Path, key: RegionKey, palettes: &mut Palettes) -> Option<Region> {
    let packed = fs::read(region_path(dir, key)).ok()?;
    let data = miniz_oxide::inflate::decompress_to_vec(&packed).ok()?;
    let mut reader = Reader::new(&data);
    let modified = {
        let bytes = reader.take(8)?;
        let mut array = [0_u8; 8];
        array.copy_from_slice(bytes);
        i64::from_le_bytes(array)
    };
    let le_u32 = |reader: &mut Reader<'_>| -> Option<usize> {
        let bytes = reader.take(4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
    };
    let count = le_u32(&mut reader)?;
    let mut states = Vec::new();
    for _ in 0..count.min(65_535) {
        let name = reader.utf(MAX_STRING)?;
        let mut properties = Vec::new();
        for _ in 0..reader.varint()?.min(64) {
            properties.push((reader.utf(MAX_STRING)?, reader.utf(MAX_STRING)?));
        }
        states.push(palettes.state((name, properties)));
    }
    let count = le_u32(&mut reader)?;
    let mut biomes = Vec::new();
    for _ in 0..count.min(65_535) {
        biomes.push(palettes.biome(&reader.utf(MAX_STRING)?));
    }
    let mut region = Region::empty();
    region.modified = modified;
    for slot in &mut region.tiles {
        if reader.u8()? == 0 {
            continue;
        }
        let mut tile = Vec::with_capacity(256);
        for _ in 0..256 {
            let bytes = reader.take(9)?;
            let state = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
            let biome = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
            tile.push(Pix {
                state: *states.get(state)?,
                biome: if biome == 0 {
                    0
                } else {
                    biomes.get(biome - 1)? + 1
                },
                height: i16::from_le_bytes([bytes[4], bytes[5]]),
                top: i16::from_le_bytes([bytes[6], bytes[7]]),
                water: bytes[8],
            });
        }
        *slot = Some(tile);
    }
    Some(region)
}

// ---------------------------------------------------------------------------------------------
// Sync jobs
// ---------------------------------------------------------------------------------------------

struct Pending {
    meta: HashMap<String, (i64, String)>,
    seen: HashSet<i32>,
    total: i32,
    sync_all: bool,
    dimension: String,
}

struct Part {
    x: i32,
    z: i32,
    dimension: &'static str,
    data: Vec<u8>,
    timestamp: i64,
    index: usize,
    total: usize,
}

struct Job {
    candidates: VecDeque<RegionKey>,
    meta: HashMap<String, (i64, String)>,
    out: VecDeque<Part>,
    total: usize,
    done: usize,
    sent: bool,
    announced: bool,
}

struct Inner {
    palettes: Palettes,
    regions: HashMap<RegionKey, Region>,
    captured: HashMap<(Dim, i32, i32), u64>,
    pending: HashMap<(String, i64), Pending>,
    jobs: HashMap<String, Job>,
    cursors: HashMap<String, usize>,
    tick: u64,
    last_generation: i64,
    flush_queue: VecDeque<RegionKey>,
}

/// Walks the LOD cache's columns region by region and renders each one into the map.
struct Backfill {
    dirs: VecDeque<(Dim, PathBuf)>,
    reader: Option<(Dim, fs::ReadDir)>,
    buckets: HashMap<RegionKey, Vec<u16>>,
    scanning: bool,
    queue: VecDeque<RegionKey>,
    current: Option<(RegionKey, Vec<u16>)>,
    in_flight: Vec<(Dim, i32, i32, u64)>,
    columns: usize,
    done: usize,
    finished: bool,
}

pub struct Xaero {
    config: XaeroConfig,
    dir: PathBuf,
    inner: Mutex<Inner>,
    backfill: Mutex<Backfill>,
    last_tick: Mutex<Option<std::time::Instant>>,
}

static INSTANCE: OnceLock<Arc<Xaero>> = OnceLock::new();

/// Records a chunk the LOD pipeline just read, so pre-generated terrain reaches the map too.
pub fn capture_hook(dimension: &str, chunk_x: i32, chunk_z: i32, chunk: &Chunk) {
    if let (Some(xaero), Some(dim)) = (INSTANCE.get(), Dim::from_dimension(dimension)) {
        xaero.capture(dim, chunk_x, chunk_z, chunk);
    }
}

impl Xaero {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn capture(&self, dim: Dim, chunk_x: i32, chunk_z: i32, chunk: &Chunk) {
        let mut inner = self.inner();
        let inner = &mut *inner;
        let Some(tile) = render_tile(chunk, &mut inner.palettes) else {
            return;
        };
        let key = (dim, chunk_x.div_euclid(32), chunk_z.div_euclid(32));
        Self::ensure_region(&self.dir, inner, key);
        let tick = inner.tick;
        let now = now_seconds();
        if let Some(region) = inner.regions.get_mut(&key) {
            region.tiles[chunk_x.rem_euclid(32) as usize * REGION_CHUNKS
                + chunk_z.rem_euclid(32) as usize] = Some(tile);
            region.modified = now;
            region.zip = None;
            region.dirty = true;
            region.used = tick;
        }
        inner.last_generation = now;
        inner.captured.insert((dim, chunk_x, chunk_z), tick);
    }

    fn ensure_region(dir: &Path, inner: &mut Inner, key: RegionKey) {
        if inner.regions.contains_key(&key) {
            return;
        }
        let region = load_region(dir, key, &mut inner.palettes).unwrap_or_else(Region::empty);
        inner.regions.insert(key, region);
    }

    fn evict(&self, inner: &mut Inner) {
        while inner.regions.len() > MAX_LOADED_REGIONS {
            let oldest = inner
                .regions
                .iter()
                .filter(|(_, region)| !region.dirty)
                .min_by_key(|(_, region)| region.used)
                .map(|(key, _)| *key);
            let Some(key) = oldest else { return };
            inner.regions.remove(&key);
        }
    }

    pub fn flush(&self, limit: usize) {
        let mut inner = self.inner();
        let inner = &mut *inner;
        let dirty: Vec<RegionKey> = inner
            .regions
            .iter()
            .filter(|(_, region)| region.dirty)
            .map(|(key, _)| *key)
            .take(limit)
            .collect();
        for key in dirty {
            if let Some(region) = inner.regions.get_mut(&key) {
                save_region(&self.dir, key, region, &inner.palettes);
                region.dirty = false;
            }
        }
        inner.flush_queue.clear();
    }

    async fn on_join(&self, player: &Player) {
        let Some(java) = player.as_java() else { return };
        if self.config.send_channel_register {
            java.send_custom_payload(
                REGISTER.to_string(),
                format!("{SYNC_REQUEST}\0").as_bytes().to_vec(),
            )
            .await;
        }
        let mut data = Vec::new();
        put_utf(&mut data, MAPSYNCER_VERSION);
        data.extend_from_slice(&self.inner().last_generation.to_be_bytes());
        data.extend_from_slice(&self.config.auto_sync_interval_minutes.to_be_bytes());
        data.push(UPDATE_MODE_DISABLED);
        data.extend_from_slice(&0_i32.to_be_bytes());
        put_utf(&mut data, &self.config.server_name);
        java.send_custom_payload(SERVER_INSTALLED.to_string(), data)
            .await;
    }

    async fn request(&self, server: &Server, player: &Player, data: &[u8]) {
        let Some(request) = parse_request(data) else {
            warn!(player = %player.get_name(), "Ignoring a malformed MapSyncer request");
            return;
        };
        let name = player.get_name();
        let mut inner = self.inner();
        let key = (name.clone(), request.request_id);
        let entry = inner.pending.entry(key.clone()).or_insert_with(|| Pending {
            meta: HashMap::new(),
            seen: HashSet::new(),
            total: request.total_parts.max(1),
            sync_all: request.sync_all,
            dimension: request.dimension.clone(),
        });
        if request.total_parts > MAX_REQUEST_PARTS
            || entry.meta.len() + request.meta.len() > MAX_REQUEST_ENTRIES
        {
            inner.pending.remove(&key);
            return;
        }
        entry.meta.extend(request.meta);
        entry.seen.insert(request.part_index);
        if i32::try_from(entry.seen.len()).unwrap_or(0) < entry.total {
            return;
        }
        let Some(done) = inner.pending.remove(&key) else {
            return;
        };
        drop(inner);
        self.start_job(server, player, done).await;
    }

    async fn start_job(&self, _server: &Server, player: &Player, request: Pending) {
        let dims: Vec<Dim> = if request.sync_all {
            Dim::ALL.to_vec()
        } else {
            Dim::from_xaero(&request.dimension).into_iter().collect()
        };
        let name = player.get_name();
        let Some(java) = player.as_java() else { return };
        if dims.is_empty() {
            send_response(&java, self.config.world_id, &[], true, "dim_not_available").await;
            return;
        }
        let (px, _, pz) = player.get_position();
        let (center_x, center_z) = ((px.floor() as i32) >> 9, (pz.floor() as i32) >> 9);
        let radius = self.config.radius_regions;
        let mut inner = self.inner();
        let mut seen: HashSet<RegionKey> = HashSet::new();
        for dim in &dims {
            for (key, region) in &inner.regions {
                if key.0 == *dim && region.tiles.iter().any(Option::is_some) {
                    seen.insert(*key);
                }
            }
            if let Ok(entries) = fs::read_dir(self.dir.join(dim.folder())) {
                for entry in entries.flatten() {
                    let file = entry.file_name().to_string_lossy().into_owned();
                    let Some(stem) = file.strip_suffix(".bin") else {
                        continue;
                    };
                    if let Some((x, z)) = stem.split_once('_')
                        && let (Ok(x), Ok(z)) = (x.parse::<i32>(), z.parse::<i32>())
                    {
                        seen.insert((*dim, x, z));
                    }
                }
            }
        }
        let mut candidates: Vec<RegionKey> = seen
            .into_iter()
            .filter(|(_, x, z)| (x - center_x).abs() <= radius && (z - center_z).abs() <= radius)
            .collect();
        candidates.sort_by_key(|(_, x, z)| (x - center_x).pow(2) + (z - center_z).pow(2));
        if candidates.is_empty() {
            drop(inner);
            send_response(&java, self.config.world_id, &[], true, "no_cache").await;
            return;
        }
        let total = candidates.len();
        inner.jobs.insert(
            name,
            Job {
                candidates: candidates.into(),
                meta: request.meta,
                out: VecDeque::new(),
                total,
                done: 0,
                sent: false,
                announced: false,
            },
        );
    }

    async fn tick(&self, server: &Server) {
        let (tick, flush_due) = {
            let mut inner = self.inner();
            inner.tick += 1;
            (
                inner.tick,
                inner.tick % (self.config.flush_interval_seconds * TICKS_PER_SECOND) == 0,
            )
        };
        let busy = {
            let mut last = self
                .last_tick
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = std::time::Instant::now();
            let busy = last.is_some_and(|before| now.duration_since(before) > BUSY_TICK);
            *last = Some(now);
            busy
        };
        self.capture_near_players(server, tick);
        self.backfill_tick(server, tick, busy);
        self.advance_jobs(server).await;
        if flush_due {
            self.flush(8);
        }
        let mut inner = self.inner();
        let inner = &mut *inner;
        self.evict(inner);
        // Captured chunks that have long since been due again do not need to be remembered.
        if tick % (TICKS_PER_SECOND * 60) == 0 {
            let limit = self.config.recapture_seconds * TICKS_PER_SECOND;
            inner
                .captured
                .retain(|_, at| tick.saturating_sub(*at) < limit);
        }
    }

    /// Whether the map still lacks the chunk, loading the region file if needed.
    fn lacks_tile(&self, dim: Dim, chunk_x: i32, chunk_z: i32) -> bool {
        let mut inner = self.inner();
        let inner = &mut *inner;
        let key = (dim, chunk_x.div_euclid(32), chunk_z.div_euclid(32));
        Self::ensure_region(&self.dir, inner, key);
        let tick = inner.tick;
        inner.regions.get_mut(&key).is_none_or(|region| {
            region.used = tick;
            region.tiles
                [chunk_x.rem_euclid(32) as usize * REGION_CHUNKS + chunk_z.rem_euclid(32) as usize]
                .is_none()
        })
    }

    fn backfill_tick(&self, server: &Server, tick: u64, busy: bool) {
        let mut state = self
            .backfill
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = &mut *state;
        if state.finished {
            return;
        }
        if state.scanning {
            self.backfill_scan(state);
            return;
        }

        let find_world = |dim: Dim| {
            let dimension = match dim {
                Dim::Overworld => "minecraft:overworld",
                Dim::End => "minecraft:the_end",
            };
            server
                .get_all_worlds()
                .into_iter()
                .find(|world| world.get_dimension() == dimension)
        };

        let mut polled = 0;
        let mut index = 0;
        while index < state.in_flight.len() && polled < BACKFILL_POLL_PER_TICK {
            let (dim, chunk_x, chunk_z, since) = state.in_flight[index];
            polled += 1;
            let world = find_world(dim);
            let chunk = world
                .as_ref()
                .and_then(|world| world.get_chunk(chunk_x, chunk_z));
            if let Some(chunk) = chunk {
                self.capture(dim, chunk_x, chunk_z, &chunk);
                state.done += 1;
            } else if tick.saturating_sub(since) < BACKFILL_TIMEOUT_TICKS {
                index += 1;
                continue;
            }
            if let Some(world) = world {
                world.set_chunk_force_loaded(chunk_x, chunk_z, false);
            }
            state.in_flight.swap_remove(index);
        }

        if !busy {
            let mut started = 0;
            while started < self.config.backfill_chunks_per_tick
                && state.in_flight.len() < self.config.backfill_in_flight
            {
                let Some(((dim, region_x, region_z), list)) = state.current.as_mut() else {
                    let Some(next) = state.queue.pop_front() else {
                        break;
                    };
                    let mut list = state.buckets.remove(&next).unwrap_or_default();
                    list.sort_unstable();
                    list.dedup();
                    state.current = Some((next, list));
                    continue;
                };
                let Some(packed) = list.pop() else {
                    state.current = None;
                    continue;
                };
                let (dim, chunk_x, chunk_z) = (
                    *dim,
                    *region_x * 32 + i32::from(packed / 32),
                    *region_z * 32 + i32::from(packed % 32),
                );
                if !self.lacks_tile(dim, chunk_x, chunk_z) {
                    state.done += 1;
                    continue;
                }
                let Some(world) = find_world(dim) else {
                    continue;
                };
                if let Some(chunk) = world.get_chunk(chunk_x, chunk_z) {
                    self.capture(dim, chunk_x, chunk_z, &chunk);
                    state.done += 1;
                } else {
                    world.set_chunk_force_loaded(chunk_x, chunk_z, true);
                    state.in_flight.push((dim, chunk_x, chunk_z, tick));
                }
                started += 1;
            }
        }

        if tick % (TICKS_PER_SECOND * 60) == 0 {
            info!(
                done = state.done,
                total = state.columns,
                "Xaero map backfill"
            );
        }
        if state.current.is_none() && state.queue.is_empty() && state.in_flight.is_empty() {
            state.finished = true;
            self.flush(usize::MAX);
            if let Err(error) =
                fs::write(self.dir.join(BACKFILL_DONE_FILE), state.columns.to_string())
            {
                warn!(%error, "Could not record the finished Xaero backfill");
            }
            info!(columns = state.columns, "Xaero map backfill finished");
        }
    }

    /// Lists the cached columns per region; a slice of a folder per tick keeps the server responsive.
    fn backfill_scan(&self, state: &mut Backfill) {
        for _ in 0..BACKFILL_SCAN_PER_TICK {
            if state.reader.is_none() {
                let Some((dim, path)) = state.dirs.pop_front() else {
                    state.scanning = false;
                    let mut keys: Vec<RegionKey> = state.buckets.keys().copied().collect();
                    keys.sort_by_key(|(dim, x, z)| (*dim as u8, *x, *z));
                    state.queue = keys.into();
                    info!(
                        columns = state.columns,
                        regions = state.queue.len(),
                        "Xaero map backfill started"
                    );
                    return;
                };
                match fs::read_dir(&path) {
                    Ok(reader) => state.reader = Some((dim, reader)),
                    Err(error) => {
                        warn!(path = %path.display(), %error, "Could not read the LOD cache for the Xaero backfill")
                    }
                }
                continue;
            }
            let Some((dim, reader)) = state.reader.as_mut() else {
                continue;
            };
            let dim = *dim;
            let Some(entry) = reader.next() else {
                state.reader = None;
                continue;
            };
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some((chunk_x, chunk_z)) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".vss"))
                .and_then(|name| name.split_once('_'))
                .and_then(|(x, z)| Some((x.parse::<i32>().ok()?, z.parse::<i32>().ok()?)))
            else {
                continue;
            };
            let local =
                u16::try_from(chunk_x.rem_euclid(32) * 32 + chunk_z.rem_euclid(32)).unwrap_or(0);
            state
                .buckets
                .entry((dim, chunk_x.div_euclid(32), chunk_z.div_euclid(32)))
                .or_default()
                .push(local);
            state.columns += 1;
        }
    }

    fn capture_near_players(&self, server: &Server, tick: u64) {
        let radius = self.config.capture_radius_chunks;
        let side = usize::try_from(radius * 2 + 1).unwrap_or(1);
        let area = side * side;
        let recapture = self.config.recapture_seconds * TICKS_PER_SECOND;
        for player in server.get_all_players() {
            let world = player.get_world();
            if !super::is_main_world(server, &world) {
                continue;
            }
            let Some(dim) = Dim::from_dimension(&world.get_dimension()) else {
                continue;
            };
            let name = player.get_name();
            let (px, _, pz) = player.get_position();
            let (center_x, center_z) = ((px.floor() as i32) >> 4, (pz.floor() as i32) >> 4);
            let mut cursor = self.inner().cursors.get(&name).copied().unwrap_or(0);
            let mut rendered = 0;
            let mut looked = 0;
            while rendered < self.config.capture_chunks_per_tick
                && looked < self.config.capture_chunks_per_tick * 16
            {
                let offset = cursor % area;
                cursor += 1;
                looked += 1;
                let chunk_x = center_x - radius + i32::try_from(offset % side).unwrap_or(0);
                let chunk_z = center_z - radius + i32::try_from(offset / side).unwrap_or(0);
                let due = {
                    let inner = self.inner();
                    inner
                        .captured
                        .get(&(dim, chunk_x, chunk_z))
                        .is_none_or(|at| tick.saturating_sub(*at) >= recapture)
                };
                if !due {
                    continue;
                }
                if let Some(chunk) = world.get_chunk(chunk_x, chunk_z) {
                    self.capture(dim, chunk_x, chunk_z, &chunk);
                    rendered += 1;
                }
            }
            self.inner().cursors.insert(name, cursor);
        }
    }

    async fn advance_jobs(&self, server: &Server) {
        let names: Vec<String> = self.inner().jobs.keys().cloned().collect();
        for name in names {
            let Some(player) = server
                .get_all_players()
                .into_iter()
                .find(|p| p.get_name() == name)
            else {
                self.inner().jobs.remove(&name);
                continue;
            };
            let Some(java) = player.as_java() else {
                self.inner().jobs.remove(&name);
                continue;
            };
            self.advance_job(&name, &java).await;
        }
    }

    async fn advance_job(&self, name: &str, java: &pumpkin_plugin_api::player::JavaPlayer) {
        let Some(mut job) = self.take_job(name) else {
            return;
        };
        if !job.announced {
            job.announced = true;
            let mut progress = Vec::new();
            progress.extend_from_slice(&0_i32.to_be_bytes());
            progress.extend_from_slice(&i32::try_from(job.total).unwrap_or(0).to_be_bytes());
            put_utf(&mut progress, "Sync started");
            java.send_custom_payload(SYNC_PROGRESS.to_string(), progress)
                .await;
        }
        self.queue_regions(&mut job);
        let finished = job.candidates.is_empty();
        let mut batch: Vec<Part> = Vec::new();
        let mut bytes = 0;
        while let Some(part) = job.out.front() {
            if !batch.is_empty() && bytes + part.data.len() > self.config.max_packet_bytes {
                break;
            }
            bytes += part.data.len();
            batch.extend(job.out.pop_front());
        }
        let terminal = finished && job.out.is_empty();
        if !batch.is_empty() {
            job.sent = true;
            send_parts(java, self.config.world_id, &batch, terminal, "ok").await;
            if !terminal {
                let mut progress = Vec::new();
                progress.extend_from_slice(&i32::try_from(job.done).unwrap_or(0).to_be_bytes());
                progress.extend_from_slice(&i32::try_from(job.total).unwrap_or(0).to_be_bytes());
                put_utf(
                    &mut progress,
                    &format!("Sending regions {}/{}", job.done, job.total),
                );
                java.send_custom_payload(SYNC_PROGRESS.to_string(), progress)
                    .await;
            }
        } else if terminal {
            send_response(
                java,
                self.config.world_id,
                &[],
                true,
                if job.sent { "ok" } else { "uptodate" },
            )
            .await;
        }
        if !terminal {
            self.inner().jobs.insert(name.to_string(), job);
        }
    }

    fn take_job(&self, name: &str) -> Option<Job> {
        self.inner().jobs.remove(name)
    }

    /// Fills the job's outgoing parts with the regions this tick may look at.
    fn queue_regions(&self, job: &mut Job) {
        let mut guard = self.inner();
        let inner = &mut *guard;
        let tick = inner.tick;
        for _ in 0..self.config.regions_per_tick {
            if job.out.len() * PART_BYTES >= self.config.max_packet_bytes * 4 {
                break;
            }
            let Some(key) = job.candidates.pop_front() else {
                break;
            };
            job.done += 1;
            Self::ensure_region(&self.dir, inner, key);
            let Some(region) = inner.regions.get_mut(&key) else {
                continue;
            };
            region.used = tick;
            if region.tiles.iter().all(Option::is_none) {
                continue;
            }
            if region.zip.is_none() {
                let data = zip_region(&encode_region(&region.tiles, &inner.palettes));
                let hash = format!("{:08x}", crc32fast::hash(&data));
                region.zip = Some((data, hash));
            }
            let Some((data, hash)) = &region.zip else {
                continue;
            };
            let timestamp = region.modified;
            let path = format!("{}/{}_{}", key.0.folder(), key.1, key.2);
            if let Some((client_time, client_hash)) = job.meta.get(&path)
                && !client_hash.is_empty()
                && client_hash != DEFAULT_HASH
                && (client_hash == hash || *client_time >= timestamp)
            {
                continue;
            }
            let total = data.len().div_ceil(PART_BYTES);
            if total > MAX_REGION_PARTS {
                continue;
            }
            for (index, piece) in data.chunks(PART_BYTES).enumerate() {
                job.out.push_back(Part {
                    x: key.1,
                    z: key.2,
                    dimension: key.0.folder(),
                    data: piece.to_vec(),
                    timestamp,
                    index,
                    total,
                });
            }
        }
    }

    fn leave(&self, name: &str) {
        let mut inner = self.inner();
        inner.jobs.remove(name);
        inner.cursors.remove(name);
        inner.pending.retain(|(player, _), _| player != name);
    }
}

struct Request {
    meta: HashMap<String, (i64, String)>,
    part_index: i32,
    total_parts: i32,
    sync_all: bool,
    dimension: String,
    request_id: i64,
}

fn parse_request(data: &[u8]) -> Option<Request> {
    let mut reader = Reader::new(data);
    let size = reader.i32()?;
    if !(0..=MAX_ENTRIES_PER_PART).contains(&size) {
        return None;
    }
    let mut meta = HashMap::new();
    for _ in 0..size {
        let path = reader.utf(MAX_STRING)?;
        let time = reader.i64()?;
        let hash = reader.utf(64)?;
        meta.insert(path, (time, hash));
    }
    let (mut part_index, mut total_parts) = (0, 0);
    if reader.left() > 0 && reader.bool()? {
        part_index = reader.i32()?;
        total_parts = reader.i32()?;
    }
    let mut sync_all = false;
    let mut dimension = String::new();
    if reader.left() > 0 {
        sync_all = reader.bool()?;
        if !sync_all && reader.left() > 0 {
            dimension = reader.utf(MAX_STRING)?;
        }
    } else if meta.is_empty() {
        sync_all = true;
    }
    if reader.left() > 0 {
        reader.bool()?;
    }
    let request_id = if reader.left() >= 8 { reader.i64()? } else { 0 };
    if total_parts > 0 && !(0..total_parts).contains(&part_index) {
        return None;
    }
    Some(Request {
        meta,
        part_index,
        total_parts,
        sync_all,
        dimension,
        request_id,
    })
}

async fn send_parts(
    java: &pumpkin_plugin_api::player::JavaPlayer,
    world_id: i32,
    parts: &[Part],
    complete: bool,
    status: &str,
) {
    let mut data = Vec::new();
    data.extend_from_slice(&world_id.to_be_bytes());
    data.extend_from_slice(&i32::try_from(parts.len()).unwrap_or(0).to_be_bytes());
    for part in parts {
        data.extend_from_slice(&part.x.to_be_bytes());
        data.extend_from_slice(&part.z.to_be_bytes());
        put_utf(&mut data, part.dimension);
        put_varint(&mut data, part.data.len());
        data.extend_from_slice(&part.data);
        data.extend_from_slice(&part.timestamp.to_be_bytes());
        // Surface layer: no cave layer.
        data.push(0);
        data.push(u8::from(part.total > 1));
        if part.total > 1 {
            data.extend_from_slice(&i32::try_from(part.index).unwrap_or(0).to_be_bytes());
            data.extend_from_slice(&i32::try_from(part.total).unwrap_or(0).to_be_bytes());
        }
    }
    data.push(u8::from(complete));
    put_utf(&mut data, status);
    java.send_custom_payload(SYNC_RESPONSE.to_string(), data)
        .await;
}

async fn send_response(
    java: &pumpkin_plugin_api::player::JavaPlayer,
    world_id: i32,
    parts: &[Part],
    complete: bool,
    status: &str,
) {
    send_parts(java, world_id, parts, complete, status).await;
}

// ---------------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------------

struct PayloadHandler(Arc<Xaero>);

impl EventHandler<PlayerCustomPayloadEvent> for PayloadHandler {
    async fn handle(&self, server: Server, event_ref: EventRef<'_, PlayerCustomPayloadEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        if event.channel == SYNC_REQUEST {
            self.0.request(&server, &event.player, &event.data).await;
        }
    }
}

struct JoinHandler(Arc<Xaero>);

impl EventHandler<PlayerJoinEvent> for JoinHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerJoinEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        self.0.on_join(&event.player).await;
    }
}

struct LeaveHandler(Arc<Xaero>);

impl EventHandler<PlayerLeaveEvent> for LeaveHandler {
    async fn handle(&self, _server: Server, event_ref: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(event) = event_ref.get() else {
            return;
        };
        self.0.leave(&event.player.get_name());
    }
}

struct TickHandler(Arc<Xaero>);

impl EventHandler<ServerTickEndEvent> for TickHandler {
    async fn handle(&self, server: Server, _event: EventRef<'_, ServerTickEndEvent>) {
        self.0.tick(&server).await;
    }
}

/// Starts the map sync when the config asks for it.
pub fn register(
    context: &Context,
    config: XaeroConfig,
    data_dir: &Path,
) -> pumpkin_plugin_api::Result<()> {
    if !config.enabled {
        return Ok(());
    }
    let dir = data_dir.join("xaero");
    if let Err(error) = fs::create_dir_all(&dir) {
        warn!(path = %dir.display(), %error, "Could not create the Xaero map folder");
    }
    let cache_dir = data_dir.join("lod-cache");
    let backfill_wanted = config.backfill && !dir.join(BACKFILL_DONE_FILE).exists();
    let xaero = Arc::new(Xaero {
        config: config.sanitized(),
        backfill: Mutex::new(Backfill::new(&cache_dir, backfill_wanted)),
        last_tick: Mutex::new(None),
        dir,
        inner: Mutex::new(Inner {
            palettes: Palettes::new(),
            regions: HashMap::new(),
            captured: HashMap::new(),
            pending: HashMap::new(),
            jobs: HashMap::new(),
            cursors: HashMap::new(),
            tick: 0,
            last_generation: now_seconds(),
            flush_queue: VecDeque::new(),
        }),
    });
    let _ = INSTANCE.set(Arc::clone(&xaero));
    context.register_event_handler(
        PayloadHandler(Arc::clone(&xaero)),
        EventPriority::Normal,
        false,
    );
    context.register_event_handler(
        JoinHandler(Arc::clone(&xaero)),
        EventPriority::Normal,
        false,
    );
    context.register_event_handler(
        LeaveHandler(Arc::clone(&xaero)),
        EventPriority::Normal,
        false,
    );
    context.register_event_handler(TickHandler(xaero), EventPriority::Normal, false);
    info!("Xaero map sync (MapSyncer protocol) enabled");
    Ok(())
}

impl Backfill {
    fn new(cache_dir: &Path, wanted: bool) -> Self {
        let mut dirs = VecDeque::new();
        if wanted && let Ok(versions) = fs::read_dir(cache_dir) {
            for version in versions.flatten() {
                for (dim, folder) in [
                    (Dim::Overworld, "minecraft_overworld"),
                    (Dim::End, "minecraft_the_end"),
                ] {
                    let path = version.path().join(folder);
                    if path.is_dir() {
                        dirs.push_back((dim, path));
                    }
                }
            }
        }
        Self {
            dirs,
            reader: None,
            buckets: HashMap::new(),
            scanning: wanted,
            queue: VecDeque::new(),
            current: None,
            in_flight: Vec::new(),
            columns: 0,
            done: 0,
            finished: !wanted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(state: u16, biome: u16, height: i16, water: u8) -> Pix {
        Pix {
            state,
            biome,
            height,
            top: height + i16::from(water),
            water,
        }
    }

    #[test]
    fn region_header_and_empty_tiles() {
        let palettes = Palettes::new();
        let tiles: Vec<Option<Tile>> = vec![None; REGION_CHUNKS * REGION_CHUNKS];
        let bytes = encode_region(&tiles, &palettes);
        assert_eq!(&bytes[..5], &[0xFF, 0x00, 0x06, 0x00, 0x08]);
        // 64 tile chunks of one coordinate byte and sixteen "no tile" markers.
        assert_eq!(bytes.len(), 5 + 64 * (1 + 16 * 4));
        assert_eq!(bytes[5], 0);
        assert_eq!(&bytes[6..10], &(-1_i32).to_be_bytes());
    }

    #[test]
    fn grass_pixel_skips_its_block_state_and_names_new_palette_entries() {
        let mut palettes = Palettes::new();
        let grass = palettes.state(("minecraft:grass_block".into(), Vec::new()));
        let plains = palettes.biome("minecraft:plains");
        let mut writer = XaeroWriter {
            out: Vec::new(),
            palettes: &palettes,
            block_palette: HashMap::new(),
            biome_palette: HashMap::new(),
        };
        writer.pixel(pixel(grass, plains + 1, 64, 0));
        let params =
            i32::from_be_bytes([writer.out[0], writer.out[1], writer.out[2], writer.out[3]]);
        // Not "not grass", light 15, height 64, a biome that is new in the palette.
        assert_eq!(params & 1, 0);
        assert_eq!((params >> 8) & 0xF, 15);
        assert_eq!((params >> 12) & 0xFF, 64);
        assert_ne!(params & 0x10_0000, 0);
        assert_ne!(params & 0x40_0000, 0);
        assert_eq!(params & 0x20_0000, 0);
        assert_eq!(&writer.out[4..6], &[0, 16]);
        assert_eq!(&writer.out[6..], b"minecraft:plains");
        // The second pixel refers to the biome by index.
        let before = writer.out.len();
        writer.pixel(pixel(grass, plains + 1, 64, 0));
        assert_eq!(writer.out.len() - before, 8);
    }

    #[test]
    fn water_pixel_carries_an_overlay_and_top_height() {
        let mut palettes = Palettes::new();
        let sand = palettes.state(("minecraft:sand".into(), Vec::new()));
        let mut writer = XaeroWriter {
            out: Vec::new(),
            palettes: &palettes,
            block_palette: HashMap::new(),
            biome_palette: HashMap::new(),
        };
        writer.pixel(pixel(sand, 0, 40, 5));
        let params =
            i32::from_be_bytes([writer.out[0], writer.out[1], writer.out[2], writer.out[3]]);
        assert_ne!(params & 2, 0);
        assert_ne!(params & 0x100_0000, 0);
        assert_ne!(params & 0x20_0000, 0);
        // Block state NBT, the top height byte, then one overlay.
        let tail = &writer.out[writer.out.len() - 6..];
        assert_eq!(tail[0], 45);
        assert_eq!(tail[1], 1);
        let overlay = i32::from_be_bytes([tail[2], tail[3], tail[4], tail[5]]);
        assert_eq!(overlay, (15 << 4) | (5 << 11));
    }

    #[test]
    fn request_round_trip_of_the_mod_layout() {
        let mut data = Vec::new();
        data.extend_from_slice(&1_i32.to_be_bytes());
        put_utf(&mut data, "null/0_0");
        data.extend_from_slice(&1234_i64.to_be_bytes());
        put_utf(&mut data, "deadbeef");
        data.push(0);
        data.push(0);
        put_utf(&mut data, "null");
        data.push(1);
        data.extend_from_slice(&77_i64.to_be_bytes());
        let request = parse_request(&data).expect("request");
        assert_eq!(request.meta["null/0_0"], (1234, "deadbeef".to_string()));
        assert!(!request.sync_all);
        assert_eq!(request.dimension, "null");
        assert_eq!(request.request_id, 77);
    }

    #[test]
    fn zip_is_readable() {
        let data = vec![7_u8; 5000];
        let zip = zip_region(&data);
        assert_eq!(&zip[..4], &[0x50, 0x4B, 0x03, 0x04]);
        assert_eq!(
            &zip[zip.len() - 22..zip.len() - 18],
            &[0x50, 0x4B, 0x05, 0x06]
        );
        let start = 30 + b"region.xaero".len();
        let compressed_len = u32::from_le_bytes([zip[18], zip[19], zip[20], zip[21]]) as usize;
        let inflated = miniz_oxide::inflate::decompress_to_vec(&zip[start..start + compressed_len])
            .expect("inflate");
        assert_eq!(inflated, data);
    }
}
