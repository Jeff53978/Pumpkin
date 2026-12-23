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
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use miniz_oxide::{
    deflate::core::{
        CompressorOxide, TDEFLFlush, TDEFLStatus, compress_to_output,
        create_comp_flags_from_zip_params,
    },
    inflate::{
        TINFLStatus,
        core::{
            DecompressorOxide, decompress, inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
        },
        decompress_to_vec_with_limit,
    },
};
use pumpkin_plugin_api::{
    Context, Server,
    events::{
        EventHandler, EventPriority, EventRef, PlayerCustomPayloadEvent, PlayerJoinEvent,
        PlayerLeaveEvent, ServerTickEndEvent,
    },
    player::Player,
    wit::pumpkin::plugin::world::block_state_to_info,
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
const BUSY_TICK: Duration = Duration::from_millis(60);
/// The map runs inside the server tick, so each part stops for this tick once its time is up.
const CAPTURE_BUDGET: Duration = Duration::from_millis(2);
const STORE_BUDGET: Duration = Duration::from_millis(2);
const SYNC_BUDGET: Duration = Duration::from_millis(2);
/// How much of a region is encoded, packed or unpacked between two looks at the clock.
const STEP_TILES: usize = 32;
const STEP_BYTES: usize = 32 * 1024;
const PIX_BYTES: usize = 9;
const STORED_REGION_BYTES: usize = REGION_CHUNKS * REGION_CHUNKS * (1 + 256 * PIX_BYTES);
const STORE_LEVEL: u8 = 4;
const ZIP_LEVEL: u8 = 6;
/// Enough of a packed region file to read when the region was last modified.
const HEADER_BYTES: u64 = 4096;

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

#[derive(Clone, Copy, PartialEq, Eq)]
struct Pix {
    state: u16,
    /// Biome index plus one, 0 for none.
    biome: u16,
    height: i16,
    top: i16,
    water: u8,
}

/// Shared, so a region can be written out over several ticks from a cheap copy.
type Tile = Arc<Vec<Pix>>;

fn render_tile(chunk: &Chunk, palettes: &mut Palettes) -> Option<Tile> {
    let (low, high) = chunk.get_section_y_range();
    // Read from the top down and only as deep as the surface goes: a section is an 8 KB copy.
    let mut below = (low..=high).rev();
    let mut sections: Vec<(i32, Vec<u16>, bool)> = Vec::new();
    let mut biomes: Vec<Option<Vec<u16>>> = Vec::new();
    let mut tile = Vec::with_capacity(256);
    let floor = i16::try_from(low * 16).unwrap_or(i16::MIN);
    for x in 0..16_usize {
        for z in 0..16_usize {
            let mut water = 0_u8;
            let mut top: Option<i16> = None;
            let mut found = None;
            let mut index = 0;
            'scan: loop {
                if index == sections.len() {
                    let Some(section_y) = below.next() else {
                        break;
                    };
                    let ids = chunk.get_block_state_ids(section_y);
                    if ids.len() != 4096 {
                        return None;
                    }
                    let empty = ids.iter().all(|id| *id == 0);
                    sections.push((section_y, ids, empty));
                    biomes.push(None);
                }
                let (section_y, ids, empty) = &sections[index];
                if *empty {
                    index += 1;
                    continue;
                }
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
                index += 1;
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
                        .map(|biome| palettes.biome(&crate::biome_identity(biome)) + 1)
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
    Some(Arc::new(tile))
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

fn region_header() -> Vec<u8> {
    let mut out = vec![0xFF];
    out.extend_from_slice(&((FORMAT_MAJOR << 16) | FORMAT_MINOR).to_be_bytes());
    out
}

fn encode_tile_chunk(writer: &mut XaeroWriter<'_>, tiles: &[Option<Tile>], index: usize) {
    let tile_chunk_x = index / TILE_CHUNK_SIDE;
    let tile_chunk_z = index % TILE_CHUNK_SIDE;
    writer.out.push(((tile_chunk_x << 4) | tile_chunk_z) as u8);
    for tile_i in 0..TILES_PER_TILE_CHUNK {
        for tile_j in 0..TILES_PER_TILE_CHUNK {
            let chunk_x = tile_chunk_x * TILES_PER_TILE_CHUNK + tile_i;
            let chunk_z = tile_chunk_z * TILES_PER_TILE_CHUNK + tile_j;
            let Some(tile) = &tiles[chunk_x * REGION_CHUNKS + chunk_z] else {
                writer.out.extend_from_slice(&(-1_i32).to_be_bytes());
                continue;
            };
            for pix in tile.iter() {
                writer.pixel(*pix);
            }
            writer.out.push(1);
            writer.out.extend_from_slice(&i32::MAX.to_be_bytes());
            writer.out.push(0);
        }
    }
}

/// Raw deflate over input that arrives in pieces.
struct Deflater {
    compressor: Box<CompressorOxide>,
    out: Vec<u8>,
}

impl Deflater {
    fn new(level: u8) -> Self {
        let flags = create_comp_flags_from_zip_params(level.into(), 0, 0);
        Self {
            compressor: Box::new(CompressorOxide::new(flags)),
            out: Vec::new(),
        }
    }

    fn push(&mut self, mut data: &[u8], last: bool) {
        let flush = if last {
            TDEFLFlush::Finish
        } else {
            TDEFLFlush::None
        };
        let Self { compressor, out } = self;
        loop {
            let (status, used) = compress_to_output(compressor, data, flush, |bytes| {
                out.extend_from_slice(bytes);
                true
            });
            data = data.get(used..).unwrap_or_default();
            if status != TDEFLStatus::Okay || (data.is_empty() && !last) {
                return;
            }
        }
    }

    /// Packs the next piece of `data` from `at`; true once the last one is in.
    fn step(&mut self, data: &[u8], at: &mut usize) -> bool {
        let end = (*at + STEP_BYTES).min(data.len());
        let last = end == data.len();
        self.push(&data[*at..end], last);
        *at = end;
        last
    }
}

/// Builds the zip a client gets for one region, a piece at a time.
struct ZipJob {
    key: RegionKey,
    tiles: Vec<Option<Tile>>,
    modified: i64,
    version: u64,
    next: usize,
    data: Vec<u8>,
    block_palette: HashMap<u16, i32>,
    biome_palette: HashMap<u16, i32>,
    crc: crc32fast::Hasher,
    deflater: Deflater,
    packed: usize,
}

impl ZipJob {
    fn new(key: RegionKey, region: &Region) -> Self {
        Self {
            key,
            tiles: region.tiles.clone(),
            modified: region.modified,
            version: region.version,
            next: 0,
            data: region_header(),
            block_palette: HashMap::new(),
            biome_palette: HashMap::new(),
            crc: crc32fast::Hasher::new(),
            deflater: Deflater::new(ZIP_LEVEL),
            packed: 0,
        }
    }

    /// True once the whole region is packed.
    fn step(&mut self, palettes: &Palettes) -> bool {
        if self.next < TILE_CHUNK_SIDE * TILE_CHUNK_SIDE {
            let mut writer = XaeroWriter {
                out: std::mem::take(&mut self.data),
                palettes,
                block_palette: std::mem::take(&mut self.block_palette),
                biome_palette: std::mem::take(&mut self.biome_palette),
            };
            encode_tile_chunk(&mut writer, &self.tiles, self.next);
            self.data = writer.out;
            self.block_palette = writer.block_palette;
            self.biome_palette = writer.biome_palette;
            self.next += 1;
            return false;
        }
        let from = self.packed;
        let done = self.deflater.step(&self.data, &mut self.packed);
        self.crc.update(&self.data[from..self.packed]);
        done
    }

    /// The zip and its hash.
    fn finish(self) -> (Vec<u8>, String) {
        let zip = zip_region(self.crc.finalize(), self.data.len(), &self.deflater.out);
        let hash = format!("{:08x}", crc32fast::hash(&zip));
        (zip, hash)
    }
}

/// A zip with the one `region.xaero` entry, deflated.
fn zip_region(crc: u32, length: usize, compressed: &[u8]) -> Vec<u8> {
    const NAME: &[u8] = b"region.xaero";
    let size = u32::try_from(length).unwrap_or(u32::MAX);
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
    out.extend_from_slice(compressed);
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
    /// Goes up with every changed tile, so a zip of an older state is not kept.
    version: u64,
}

impl Region {
    fn empty() -> Self {
        Self {
            tiles: vec![None; REGION_CHUNKS * REGION_CHUNKS],
            modified: 0,
            zip: None,
            dirty: false,
            used: 0,
            version: 0,
        }
    }
}

fn region_path(dir: &Path, (dim, x, z): RegionKey) -> PathBuf {
    dir.join(dim.folder()).join(format!("{x}_{z}.bin"))
}

/// When a stored region was last modified, without unpacking all of it.
fn stored_modified(dir: &Path, key: RegionKey) -> Option<i64> {
    let mut packed = Vec::new();
    fs::File::open(region_path(dir, key))
        .ok()?
        .take(HEADER_BYTES)
        .read_to_end(&mut packed)
        .ok()?;
    let size = size_of::<i64>();
    let data = match decompress_to_vec_with_limit(&packed, size) {
        Ok(data) => data,
        // There is more in the file than was asked for.
        Err(error) if error.status == TINFLStatus::HasMoreOutput => error.output,
        Err(_) => return None,
    };
    Some(i64::from_le_bytes(data.get(..size)?.try_into().ok()?))
}

/// Writes one region to disk, a piece at a time.
struct SaveJob {
    key: RegionKey,
    tiles: Vec<Option<Tile>>,
    modified: i64,
    next: usize,
    used_states: Vec<u16>,
    used_biomes: Vec<u16>,
    state_map: HashMap<u16, u16>,
    biome_map: HashMap<u16, u16>,
    body: Vec<u8>,
    deflater: Deflater,
    packed: usize,
}

impl SaveJob {
    fn new(key: RegionKey, region: &Region) -> Self {
        Self {
            key,
            tiles: region.tiles.clone(),
            modified: region.modified,
            next: 0,
            used_states: Vec::new(),
            used_biomes: Vec::new(),
            state_map: HashMap::new(),
            biome_map: HashMap::new(),
            body: Vec::with_capacity(STORED_REGION_BYTES),
            deflater: Deflater::new(STORE_LEVEL),
            packed: 0,
        }
    }

    /// True once the whole region is packed.
    fn step(&mut self, palettes: &Palettes) -> bool {
        if self.next < self.tiles.len() {
            let end = (self.next + STEP_TILES).min(self.tiles.len());
            for index in self.next..end {
                self.tile(index);
            }
            self.next = end;
            if end == self.tiles.len() {
                let head = self.head(palettes);
                self.deflater.push(&head, false);
            }
            return false;
        }
        self.deflater.step(&self.body, &mut self.packed)
    }

    fn tile(&mut self, index: usize) {
        let Some(tile) = &self.tiles[index] else {
            self.body.push(0);
            return;
        };
        self.body.push(1);
        for pix in tile.iter() {
            let state = *self.state_map.entry(pix.state).or_insert_with(|| {
                self.used_states.push(pix.state);
                u16::try_from(self.used_states.len() - 1).unwrap_or(0)
            });
            let biome = if pix.biome == 0 {
                0
            } else {
                *self.biome_map.entry(pix.biome - 1).or_insert_with(|| {
                    self.used_biomes.push(pix.biome - 1);
                    u16::try_from(self.used_biomes.len()).unwrap_or(0)
                })
            };
            self.body.extend_from_slice(&state.to_le_bytes());
            self.body.extend_from_slice(&biome.to_le_bytes());
            self.body.extend_from_slice(&pix.height.to_le_bytes());
            self.body.extend_from_slice(&pix.top.to_le_bytes());
            self.body.push(pix.water);
        }
    }

    /// The part before the tiles; the palettes in it are known once every tile is encoded.
    fn head(&self, palettes: &Palettes) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.modified.to_le_bytes());
        let count = u32::try_from(self.used_states.len()).unwrap_or(0);
        out.extend_from_slice(&count.to_le_bytes());
        for state in &self.used_states {
            let (name, properties) = &palettes.states[usize::from(*state)];
            put_utf(&mut out, name);
            put_varint(&mut out, properties.len());
            for (key, value) in properties {
                put_utf(&mut out, key);
                put_utf(&mut out, value);
            }
        }
        let count = u32::try_from(self.used_biomes.len()).unwrap_or(0);
        out.extend_from_slice(&count.to_le_bytes());
        for biome in &self.used_biomes {
            put_utf(&mut out, &palettes.biomes[usize::from(*biome)]);
        }
        out
    }

    fn write(&self, dir: &Path) {
        let path = region_path(dir, self.key);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let temporary = path.with_extension("tmp");
        if fs::write(&temporary, &self.deflater.out)
            .and_then(|()| fs::rename(&temporary, &path))
            .is_err()
        {
            warn!(path = %path.display(), "Could not save a Xaero region");
        }
    }
}

enum Loading {
    More,
    Done(Region),
    /// No such file, or one that cannot be read.
    Failed,
}

/// Reads one region from disk, a piece at a time.
struct LoadJob {
    key: RegionKey,
    packed: Vec<u8>,
    read: usize,
    inflater: Box<DecompressorOxide>,
    data: Vec<u8>,
    filled: usize,
    tiles: Option<TileReader>,
}

struct TileReader {
    region: Region,
    states: Vec<u16>,
    biomes: Vec<u16>,
    at: usize,
    next: usize,
}

impl LoadJob {
    fn new(dir: &Path, key: RegionKey) -> Option<Self> {
        Some(Self {
            key,
            packed: fs::read(region_path(dir, key)).ok()?,
            read: 0,
            inflater: Box::default(),
            data: Vec::with_capacity(STORED_REGION_BYTES + STEP_BYTES),
            filled: 0,
            tiles: None,
        })
    }

    fn step(&mut self, palettes: &mut Palettes) -> Loading {
        let Some(tiles) = &mut self.tiles else {
            return self.unpack(palettes).unwrap_or(Loading::Failed);
        };
        match tiles.step(&self.data) {
            None => Loading::Failed,
            Some(false) => Loading::More,
            Some(true) => self
                .tiles
                .take()
                .map_or(Loading::Failed, |tiles| Loading::Done(tiles.region)),
        }
    }

    fn unpack(&mut self, palettes: &mut Palettes) -> Option<Loading> {
        self.data.resize(self.filled + STEP_BYTES, 0);
        let (status, read, written) = decompress(
            &mut self.inflater,
            self.packed.get(self.read..)?,
            &mut self.data,
            self.filled,
            TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
        );
        self.read += read;
        self.filled += written;
        match status {
            TINFLStatus::HasMoreOutput => {}
            TINFLStatus::Done => {
                self.data.truncate(self.filled);
                self.tiles = Some(TileReader::new(&self.data, palettes)?);
            }
            _ => return None,
        }
        Some(Loading::More)
    }
}

impl TileReader {
    fn new(data: &[u8], palettes: &mut Palettes) -> Option<Self> {
        let mut reader = Reader::new(data);
        let modified = i64::from_le_bytes(reader.take(8)?.try_into().ok()?);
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
        Some(Self {
            region,
            states,
            biomes,
            at: reader.at,
            next: 0,
        })
    }

    /// `Some(true)` once every tile is read, `None` when the data is damaged.
    fn step(&mut self, data: &[u8]) -> Option<bool> {
        let mut reader = Reader { data, at: self.at };
        let end = (self.next + STEP_TILES).min(self.region.tiles.len());
        for slot in &mut self.region.tiles[self.next..end] {
            if reader.u8()? == 0 {
                continue;
            }
            let mut tile = Vec::with_capacity(256);
            for _ in 0..256 {
                let bytes = reader.take(PIX_BYTES)?;
                let state = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
                let biome = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
                tile.push(Pix {
                    state: *self.states.get(state)?,
                    biome: if biome == 0 {
                        0
                    } else {
                        self.biomes.get(biome - 1)? + 1
                    },
                    height: i16::from_le_bytes([bytes[4], bytes[5]]),
                    top: i16::from_le_bytes([bytes[6], bytes[7]]),
                    water: bytes[8],
                });
            }
            *slot = Some(Arc::new(tile));
        }
        self.at = reader.at;
        self.next = end;
        Some(end == self.region.tiles.len())
    }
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
    zipping: Option<ZipJob>,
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
    /// Changed regions waiting to be written.
    flush_queue: VecDeque<RegionKey>,
    saving: Option<SaveJob>,
    /// Regions waiting to be read, and the tiles captured for them in the meantime.
    load_queue: VecDeque<RegionKey>,
    loading: Option<LoadJob>,
    waiting: HashMap<RegionKey, Vec<(usize, Tile)>>,
    /// When regions that are not loaded were last modified.
    stamps: HashMap<RegionKey, i64>,
}

fn tile_index(chunk_x: i32, chunk_z: i32) -> usize {
    chunk_x.rem_euclid(32) as usize * REGION_CHUNKS + chunk_z.rem_euclid(32) as usize
}

impl Inner {
    /// Whether the region is loaded; queues it when it is not.
    fn ready(&mut self, key: RegionKey) -> bool {
        if self.regions.contains_key(&key) {
            return true;
        }
        let loading = self.loading.as_ref().is_some_and(|job| job.key == key);
        if !loading && !self.load_queue.contains(&key) {
            self.load_queue.push_back(key);
        }
        false
    }

    /// Stores a tile. One that shows what the map already had changes nothing on disk.
    fn put_tile(&mut self, key: RegionKey, index: usize, tile: Tile) {
        let Some(region) = self.regions.get_mut(&key) else {
            return;
        };
        region.used = self.tick;
        if region.tiles[index].as_ref() == Some(&tile) {
            return;
        }
        let now = now_seconds();
        region.tiles[index] = Some(tile);
        region.modified = now;
        region.zip = None;
        region.dirty = true;
        region.version += 1;
        self.last_generation = now;
    }

    fn insert_region(&mut self, key: RegionKey, mut region: Region) {
        region.used = self.tick;
        self.regions.insert(key, region);
        for (index, tile) in self.waiting.remove(&key).unwrap_or_default() {
            self.put_tile(key, index, tile);
        }
    }

    /// One piece of the region being read; false when none is.
    fn load_step(&mut self, dir: &Path) -> bool {
        let Some(job) = &mut self.loading else {
            let Some(key) = self.load_queue.pop_front() else {
                return false;
            };
            self.loading = LoadJob::new(dir, key);
            if self.loading.is_none() {
                self.insert_region(key, Region::empty());
            }
            return true;
        };
        let key = job.key;
        let region = match job.step(&mut self.palettes) {
            Loading::More => return true,
            Loading::Done(region) => region,
            Loading::Failed => Region::empty(),
        };
        self.loading = None;
        self.insert_region(key, region);
        true
    }

    /// One piece of the region being written; false when none is.
    fn save_step(&mut self, dir: &Path) -> bool {
        let Some(job) = &mut self.saving else {
            let Some(key) = self.flush_queue.pop_front() else {
                return false;
            };
            if let Some(region) = self.regions.get_mut(&key)
                && region.dirty
            {
                region.dirty = false;
                self.saving = Some(SaveJob::new(key, region));
            }
            return true;
        };
        if job.step(&self.palettes) {
            job.write(dir);
            self.saving = None;
        }
        true
    }

    fn queue_dirty(&mut self) {
        for (key, region) in &self.regions {
            if region.dirty && !self.flush_queue.contains(key) {
                self.flush_queue.push_back(*key);
            }
        }
    }

    fn last_modified(&mut self, dir: &Path, key: RegionKey) -> Option<i64> {
        if let Some(region) = self.regions.get(&key) {
            return Some(region.modified);
        }
        if let Some(modified) = self.stamps.get(&key) {
            return Some(*modified);
        }
        let modified = stored_modified(dir, key)?;
        self.stamps.insert(key, modified);
        Some(modified)
    }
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
    /// Every column is rendered and only the last regions still have to be written.
    storing: bool,
    finished: bool,
}

pub struct Xaero {
    config: XaeroConfig,
    dir: PathBuf,
    inner: Mutex<Inner>,
    backfill: Mutex<Backfill>,
    last_tick: Mutex<Option<Instant>>,
}

static INSTANCE: OnceLock<Arc<Xaero>> = OnceLock::new();

/// Records a chunk the LOD pipeline just read, so pre-generated terrain reaches the map too.
pub fn capture_hook(dimension: &str, chunk_x: i32, chunk_z: i32, chunk: &Chunk) {
    if let (Some(xaero), Some(dim)) = (INSTANCE.get(), Dim::from_dimension(dimension)) {
        xaero.capture(dim, chunk_x, chunk_z, chunk);
    }
}

/// Writes every changed region, for when the plugin stops.
pub fn flush() {
    if let Some(xaero) = INSTANCE.get() {
        xaero.flush();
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
        let index = tile_index(chunk_x, chunk_z);
        if inner.ready(key) {
            inner.put_tile(key, index, tile);
        } else {
            inner.waiting.entry(key).or_default().push((index, tile));
        }
        inner.captured.insert((dim, chunk_x, chunk_z), inner.tick);
    }

    fn evict(&self, inner: &mut Inner) {
        let saving = inner.saving.as_ref().map(|job| job.key);
        while inner.regions.len() > MAX_LOADED_REGIONS {
            let oldest = inner
                .regions
                .iter()
                // Until it is written, the file of a region being saved is out of date.
                .filter(|(key, region)| !region.dirty && saving != Some(**key))
                .min_by_key(|(_, region)| region.used)
                .map(|(key, _)| *key);
            let Some(key) = oldest else { return };
            if let Some(region) = inner.regions.remove(&key) {
                inner.stamps.insert(key, region.modified);
            }
        }
    }

    /// Reads and writes regions for as long as this tick has time for it.
    fn store_tick(&self) {
        let deadline = Instant::now() + STORE_BUDGET;
        let mut inner = self.inner();
        while (inner.load_step(&self.dir) || inner.save_step(&self.dir))
            && Instant::now() < deadline
        {}
    }

    fn flush(&self) {
        let mut inner = self.inner();
        while inner.load_step(&self.dir) {}
        inner.queue_dirty();
        while inner.save_step(&self.dir) {}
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
                zipping: None,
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
            let now = Instant::now();
            let busy = last.is_some_and(|before| now.duration_since(before) > BUSY_TICK);
            *last = Some(now);
            busy
        };
        self.capture_near_players(server, tick);
        self.backfill_tick(server, tick, busy);
        self.advance_jobs(server, tick).await;
        if flush_due {
            self.inner().queue_dirty();
        }
        self.store_tick();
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

    /// Whether the map still lacks the chunk; `None` until its region file is read.
    fn lacks_tile(&self, dim: Dim, chunk_x: i32, chunk_z: i32) -> Option<bool> {
        let mut inner = self.inner();
        let key = (dim, chunk_x.div_euclid(32), chunk_z.div_euclid(32));
        if !inner.ready(key) {
            return None;
        }
        let tick = inner.tick;
        let region = inner.regions.get_mut(&key)?;
        region.used = tick;
        Some(region.tiles[tile_index(chunk_x, chunk_z)].is_none())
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

        let mut worlds = HashMap::new();
        for world in server.get_all_worlds() {
            if let Some(dim) = Dim::from_dimension(&world.get_dimension()) {
                worlds.entry(dim).or_insert(world);
            }
        }

        let mut polled = 0;
        let mut index = 0;
        while index < state.in_flight.len() && polled < BACKFILL_POLL_PER_TICK {
            let (dim, chunk_x, chunk_z, since) = state.in_flight[index];
            polled += 1;
            let world = worlds.get(&dim);
            let chunk = world.and_then(|world| world.get_chunk(chunk_x, chunk_z));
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
                match self.lacks_tile(dim, chunk_x, chunk_z) {
                    Some(true) => {}
                    Some(false) => {
                        state.done += 1;
                        continue;
                    }
                    None => {
                        list.push(packed);
                        break;
                    }
                }
                let Some(world) = worlds.get(&dim) else {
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
            let mut inner = self.inner();
            if inner.loading.is_some() || !inner.load_queue.is_empty() {
                return;
            }
            if !state.storing {
                state.storing = true;
                inner.queue_dirty();
                return;
            }
            if inner.saving.is_some() || !inner.flush_queue.is_empty() {
                return;
            }
            state.finished = true;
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
        let deadline = Instant::now() + CAPTURE_BUDGET;
        let mut players = server.get_all_players();
        if players.is_empty() {
            return;
        }
        // Someone else goes first every tick, so running out of time hits everyone equally.
        let first = tick as usize % players.len();
        players.rotate_left(first);
        for player in players {
            if Instant::now() >= deadline {
                return;
            }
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
                && (rendered == 0 || Instant::now() < deadline)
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

    async fn advance_jobs(&self, server: &Server, tick: u64) {
        let mut names: Vec<String> = self.inner().jobs.keys().cloned().collect();
        if names.is_empty() {
            return;
        }
        let deadline = Instant::now() + SYNC_BUDGET;
        names.sort_unstable();
        let first = tick as usize % names.len();
        names.rotate_left(first);
        for name in names {
            let java = server
                .get_player_by_name(&name)
                .and_then(|player| player.as_java());
            let Some(java) = java else {
                self.inner().jobs.remove(&name);
                continue;
            };
            self.advance_job(&name, &java, deadline).await;
        }
    }

    async fn advance_job(
        &self,
        name: &str,
        java: &pumpkin_plugin_api::player::JavaPlayer,
        deadline: Instant,
    ) {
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
        self.queue_regions(&mut job, deadline);
        let finished = job.candidates.is_empty() && job.zipping.is_none();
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

    /// Fills the job's outgoing parts with the regions this tick has time for.
    fn queue_regions(&self, job: &mut Job, deadline: Instant) {
        let mut guard = self.inner();
        let inner = &mut *guard;
        let tick = inner.tick;
        let mut packed = 0;
        loop {
            if job.out.len() * PART_BYTES >= self.config.max_packet_bytes * 4 {
                return;
            }
            if let Some(zip) = &mut job.zipping {
                while !zip.step(&inner.palettes) {
                    if Instant::now() >= deadline {
                        return;
                    }
                }
                let Some(zip) = job.zipping.take() else {
                    return;
                };
                let (key, modified, version) = (zip.key, zip.modified, zip.version);
                let (data, hash) = zip.finish();
                queue_parts(job, key, modified, &data, &hash);
                if let Some(region) = inner.regions.get_mut(&key)
                    && region.version == version
                {
                    region.zip = Some((data, hash));
                }
                packed += 1;
            }
            if packed >= self.config.regions_per_tick || Instant::now() >= deadline {
                return;
            }
            let Some(key) = job.candidates.front().copied() else {
                return;
            };
            // Most of the map is already on the client: that takes its date, not its tiles.
            let wanted = inner
                .last_modified(&self.dir, key)
                .is_some_and(|modified| !has_newest(job, key, modified));
            if wanted && !inner.ready(key) {
                return;
            }
            job.candidates.pop_front();
            job.done += 1;
            let Some(region) = inner.regions.get_mut(&key).filter(|_| wanted) else {
                continue;
            };
            region.used = tick;
            if region.tiles.iter().all(Option::is_none) {
                continue;
            }
            if let Some((data, hash)) = &region.zip {
                queue_parts(job, key, region.modified, data, hash);
                packed += 1;
            } else {
                job.zipping = Some(ZipJob::new(key, region));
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

/// What the client said it has of a region, unless that is nothing.
fn client_region(job: &Job, key: RegionKey) -> Option<&(i64, String)> {
    let path = format!("{}/{}_{}", key.0.folder(), key.1, key.2);
    job.meta
        .get(&path)
        .filter(|(_, hash)| !hash.is_empty() && hash != DEFAULT_HASH)
}

fn has_newest(job: &Job, key: RegionKey, modified: i64) -> bool {
    client_region(job, key).is_some_and(|(time, _)| *time >= modified)
}

/// Splits a zipped region into parts for the client, unless it has exactly that one already.
fn queue_parts(job: &mut Job, key: RegionKey, timestamp: i64, data: &[u8], hash: &str) {
    if client_region(job, key).is_some_and(|(_, client_hash)| client_hash == hash) {
        return;
    }
    let total = data.len().div_ceil(PART_BYTES);
    if total > MAX_REGION_PARTS {
        return;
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
            saving: None,
            load_queue: VecDeque::new(),
            loading: None,
            waiting: HashMap::new(),
            stamps: HashMap::new(),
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
            storing: false,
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
        let mut writer = XaeroWriter {
            out: region_header(),
            palettes: &palettes,
            block_palette: HashMap::new(),
            biome_palette: HashMap::new(),
        };
        for index in 0..TILE_CHUNK_SIDE * TILE_CHUNK_SIDE {
            encode_tile_chunk(&mut writer, &tiles, index);
        }
        let bytes = writer.out;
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
        let mut deflater = Deflater::new(ZIP_LEVEL);
        deflater.push(&data[..3000], false);
        deflater.push(&data[3000..], true);
        let zip = zip_region(crc32fast::hash(&data), data.len(), &deflater.out);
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
