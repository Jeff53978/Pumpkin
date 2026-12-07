//! Initial light of a newly generated chunk, as vanilla leaves it after
//! `LevelLightEngine.propagateLightSources` and the queued increases have run.
//!
//! Vanilla lights a chunk by propagating into its loaded neighbors, so the light of a block is
//! the brightest path from any source within 15 blocks, also from neighboring chunks. This
//! computes that fixed point for the center chunk of the lighting cache: sources and
//! propagation run over every block within reach, and only the center chunk is written back.

use std::sync::RwLockReadGuard;

use pumpkin_data::BlockStateId;
use pumpkin_util::HeightMap;

use crate::ProtoChunk;
use crate::chunk::format::LightContainer;
use crate::chunk::palette::BlockPalette;
use crate::chunk_system::Chunk;
use crate::chunk_system::generation_cache::Cache;
use crate::generation::height_limit::HeightLimitView;
use crate::generation::proto_chunk::GenerationCache;
use crate::lighting::LightEngine;

/// Light loses at least one level per block, so no source further away reaches the chunk.
const REACH: i32 = 15;
/// Width of the area around the center chunk that can light it.
const AREA: i32 = 16 + 2 * REACH;
const COLUMNS: usize = (AREA * AREA) as usize;
const MAX_LEVEL: u8 = 15;

const DOWN: u8 = 0;
const NORTH: u8 = 2;
const SOUTH: u8 = 3;
const WEST: u8 = 4;
const EAST: u8 = 5;
const ALL_DIRECTIONS: u8 = 0b11_1111;
/// `(dx, dy, dz)` per direction bit, in vanilla `LightEngine.PROPAGATION_DIRECTIONS` order.
const OFFSETS: [(i32, i32, i32); 6] = [
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
    (-1, 0, 0),
    (1, 0, 0),
];

const fn opposite(direction: u8) -> u8 {
    direction ^ 1
}

/// Horizontal steps from a column to the nearest column of the center chunk.
const fn distance_to_center(ax: i32, az: i32) -> i32 {
    let dx = if ax < REACH {
        REACH - ax
    } else if ax >= REACH + 16 {
        ax - (REACH + 15)
    } else {
        0
    };
    let dz = if az < REACH {
        REACH - az
    } else if az >= REACH + 16 {
        az - (REACH + 15)
    } else {
        0
    };
    dx + dz
}

enum ChunkBlocks<'a> {
    Proto(&'a ProtoChunk),
    Level(RwLockReadGuard<'a, Box<[BlockPalette]>>),
    /// Outside the cache. Vanilla doesn't store light there, so nothing passes through it.
    Missing,
}

/// Block access for the 3x3 chunks around the center chunk.
struct Blocks<'a> {
    chunks: [ChunkBlocks<'a>; 9],
    min_x: i32,
    min_z: i32,
    first_chunk_x: i32,
    first_chunk_z: i32,
}

impl<'a> Blocks<'a> {
    fn new(cache: &'a Cache, center_x: i32, center_z: i32) -> Self {
        let chunks = std::array::from_fn(|slot| {
            let chunk_x = center_x - 1 + (slot / 3) as i32;
            let chunk_z = center_z - 1 + (slot % 3) as i32;
            let rel_x = chunk_x - cache.x;
            let rel_z = chunk_z - cache.z;
            if rel_x < 0 || rel_x >= cache.size || rel_z < 0 || rel_z >= cache.size {
                return ChunkBlocks::Missing;
            }
            match &cache.chunks[(rel_x * cache.size + rel_z) as usize] {
                Chunk::Proto(chunk) => ChunkBlocks::Proto(chunk),
                Chunk::Level(chunk) => ChunkBlocks::Level(
                    chunk
                        .section
                        .block_sections
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                ),
            }
        });
        Self {
            chunks,
            min_x: center_x * 16 - REACH,
            min_z: center_z * 16 - REACH,
            first_chunk_x: center_x - 1,
            first_chunk_z: center_z - 1,
        }
    }

    #[inline]
    const fn slot(&self, ax: i32, az: i32) -> usize {
        let x = self.min_x + ax;
        let z = self.min_z + az;
        (((x >> 4) - self.first_chunk_x) * 3 + ((z >> 4) - self.first_chunk_z)) as usize
    }

    /// `None` outside the cache.
    #[inline]
    fn get(&self, ax: i32, y: i32, az: i32) -> Option<BlockStateId> {
        let (local_x, local_z) = ((self.min_x + ax) & 15, (self.min_z + az) & 15);
        match &self.chunks[self.slot(ax, az)] {
            ChunkBlocks::Proto(chunk) => Some(chunk.get_block_state_raw(local_x, y, local_z)),
            ChunkBlocks::Level(sections) => Some(
                sections
                    .get((y >> 4) as usize)
                    .map_or(BlockStateId::AIR, |section| {
                        section.get(local_x as usize, (y & 15) as usize, local_z as usize)
                    }),
            ),
            ChunkBlocks::Missing => None,
        }
    }

    /// Vanilla `LightEngine.getOpacity`: at least one level is lost per block.
    #[inline]
    fn opacity(&self, ax: i32, y: i32, az: i32) -> u8 {
        self.get(ax, y, az)
            .map_or(MAX_LEVEL, |state| state.to_state().opacity.max(1))
    }

    const fn is_missing(&self, ax: i32, az: i32) -> bool {
        matches!(self.chunks[self.slot(ax, az)], ChunkBlocks::Missing)
    }
}

/// Reusable buffers for lighting one chunk at a time.
pub struct InitialLight {
    /// Light per block of the area, indexed by [`Self::index`].
    levels: Vec<u8>,
    /// Vanilla `ChunkSkyLightSources`: every block at or above this relative y is a sky source.
    lowest_source: Vec<i32>,
    /// Pending increases, one queue per level, drained from the highest level down like
    /// vanilla's `LeveledPriorityQueue`. That way a block is only propagated at its final level.
    queues: [Vec<(u32, u8)>; MAX_LEVEL as usize + 1],
    height: i32,
}

impl Default for InitialLight {
    fn default() -> Self {
        Self::new()
    }
}

impl InitialLight {
    #[must_use]
    pub fn new() -> Self {
        Self {
            levels: Vec::new(),
            lowest_source: vec![0; COLUMNS],
            queues: std::array::from_fn(|_| Vec::new()),
            height: 0,
        }
    }

    #[inline]
    const fn index(ax: i32, y: i32, az: i32) -> usize {
        ((y * AREA + az) * AREA + ax) as usize
    }

    #[inline]
    const fn coords(index: usize) -> (i32, i32, i32) {
        let index = index as i32;
        let ax = index % AREA;
        let az = (index / AREA) % AREA;
        let y = index / (AREA * AREA);
        (ax, y, az)
    }

    fn reset(&mut self, height: i32) {
        self.height = height;
        self.levels.clear();
        self.levels.resize(COLUMNS * height as usize, 0);
        for queue in &mut self.queues {
            queue.clear();
        }
    }

    /// Lights the center chunk of `cache`, replacing its sky and block light.
    pub fn light_center_chunk(&mut self, cache: &mut Cache, has_skylight: bool) {
        let center_x = cache.x + cache.size / 2;
        let center_z = cache.z + cache.size / 2;
        let bottom_y = cache.bottom_y() as i32;
        let height = i32::from(cache.height());

        let sky = has_skylight.then(|| {
            let blocks = Blocks::new(cache, center_x, center_z);
            self.reset(height);
            self.find_sky_sources(cache, &blocks, bottom_y);
            self.enqueue_sky_sources(&blocks);
            self.propagate(&blocks, true);
            self.center_sections(true)
        });

        let blocks = Blocks::new(cache, center_x, center_z);
        self.reset(height);
        self.enqueue_block_sources(cache, &blocks, bottom_y);
        self.propagate(&blocks, false);
        let block = self.center_sections(false);
        drop(blocks);

        let center_index = ((center_x - cache.x) * cache.size + (center_z - cache.z)) as usize;
        let Chunk::Proto(chunk) = &mut cache.chunks[center_index] else {
            return;
        };
        let light = &mut chunk.light;
        match sky {
            Some(sections) => light.sky_light = sections,
            None => {
                for section in &mut light.sky_light {
                    *section = LightContainer::new_empty(0);
                }
            }
        }
        light.block_light = block;
    }

    /// Vanilla `ChunkSkyLightSources.findLowestSourceY`: sky sources reach down to the first
    /// block that dampens light.
    fn find_sky_sources(&mut self, cache: &Cache, blocks: &Blocks, bottom_y: i32) {
        let height = self.height;
        for az in 0..AREA {
            for ax in 0..AREA {
                let column = (az * AREA + ax) as usize;
                if blocks.is_missing(ax, az) {
                    self.lowest_source[column] = height;
                    continue;
                }
                let top = cache.get_top_y(
                    &HeightMap::WorldSurface,
                    blocks.min_x + ax,
                    blocks.min_z + az,
                ) - bottom_y;
                let mut lowest = 0;
                let mut top_state = BlockStateId::AIR;
                for y in (0..top.min(height)).rev() {
                    let Some(state) = blocks.get(ax, y, az) else {
                        break;
                    };
                    if LightEngine::is_edge_occluded(top_state, state) {
                        lowest = y + 1;
                        break;
                    }
                    top_state = state;
                }
                self.lowest_source[column] = lowest;
            }
        }
    }

    #[inline]
    fn level(&self, index: usize, sky: bool) -> u8 {
        if sky {
            let (ax, y, az) = Self::coords(index);
            if y >= self.lowest_source[(az * AREA + ax) as usize] {
                return MAX_LEVEL;
            }
        }
        self.levels[index]
    }

    /// Vanilla `SkyLightEngine.propagateLightSources`: a source spreads down from the lowest
    /// one in its column, and sideways where the neighbor column's sources stop higher up.
    fn enqueue_sky_sources(&mut self, blocks: &Blocks) {
        let lowest_at = |lowest: &[i32], ax: i32, az: i32| {
            if (0..AREA).contains(&ax) && (0..AREA).contains(&az) && !blocks.is_missing(ax, az) {
                lowest[(az * AREA + ax) as usize]
            } else {
                i32::MIN
            }
        };
        for az in 0..AREA {
            for ax in 0..AREA {
                if distance_to_center(ax, az) >= i32::from(MAX_LEVEL) || blocks.is_missing(ax, az) {
                    continue;
                }
                let lowest = self.lowest_source[(az * AREA + ax) as usize];
                let north = lowest_at(&self.lowest_source, ax, az - 1);
                let south = lowest_at(&self.lowest_source, ax, az + 1);
                let west = lowest_at(&self.lowest_source, ax - 1, az);
                let east = lowest_at(&self.lowest_source, ax + 1, az);
                let neighbor_lowest = north.max(south).max(west).max(east);
                let top = neighbor_lowest.max(lowest + 1).min(self.height);
                for y in lowest.max(0)..top {
                    let mut directions = 0;
                    if y == lowest {
                        directions |= 1 << DOWN;
                    }
                    if y < north {
                        directions |= 1 << NORTH;
                    }
                    if y < south {
                        directions |= 1 << SOUTH;
                    }
                    if y < west {
                        directions |= 1 << WEST;
                    }
                    if y < east {
                        directions |= 1 << EAST;
                    }
                    if directions != 0 {
                        let index = Self::index(ax, y, az);
                        self.queues[MAX_LEVEL as usize].push((index as u32, directions));
                    }
                }
            }
        }
    }

    /// Vanilla `BlockLightEngine.propagateLightSources`: every emitting block is a source.
    fn enqueue_block_sources(&mut self, cache: &Cache, blocks: &Blocks, bottom_y: i32) {
        for az in 0..AREA {
            for ax in 0..AREA {
                let distance = distance_to_center(ax, az);
                if distance >= i32::from(MAX_LEVEL) || blocks.is_missing(ax, az) {
                    continue;
                }
                let top = cache.get_top_y(
                    &HeightMap::WorldSurface,
                    blocks.min_x + ax,
                    blocks.min_z + az,
                ) - bottom_y;
                for y in 0..top.min(self.height) {
                    let Some(state) = blocks.get(ax, y, az) else {
                        continue;
                    };
                    if state == BlockStateId::AIR {
                        continue;
                    }
                    let emission = state.to_state().luminance;
                    if i32::from(emission) > distance {
                        let index = Self::index(ax, y, az);
                        self.levels[index] = emission;
                        self.queues[emission as usize].push((index as u32, ALL_DIRECTIONS));
                    }
                }
            }
        }
    }

    /// Vanilla `LightEngine.propagateIncrease`, highest level first. Increases that can no
    /// longer reach the center chunk are not followed.
    fn propagate(&mut self, blocks: &Blocks, sky: bool) {
        let height = self.height;
        for level in (2..=MAX_LEVEL).rev() {
            while let Some((index, directions)) = self.queues[level as usize].pop() {
                let index = index as usize;
                if self.level(index, sky) != level {
                    // Raised again after it was queued; the newer entry propagates it.
                    continue;
                }
                let (ax, y, az) = Self::coords(index);
                for direction in 0..6u8 {
                    if directions & (1 << direction) == 0 {
                        continue;
                    }
                    let (dx, dy, dz) = OFFSETS[direction as usize];
                    let (to_x, to_y, to_z) = (ax + dx, y + dy, az + dz);
                    if !(0..AREA).contains(&to_x)
                        || !(0..AREA).contains(&to_z)
                        || !(0..height).contains(&to_y)
                    {
                        continue;
                    }
                    let to_index = Self::index(to_x, to_y, to_z);
                    let to_level = self.level(to_index, sky);
                    if level - 1 <= to_level {
                        continue;
                    }
                    let opacity = blocks.opacity(to_x, to_y, to_z);
                    if opacity >= level {
                        continue;
                    }
                    let new_level = level - opacity;
                    if new_level <= to_level {
                        continue;
                    }
                    if let (Some(from), Some(to)) =
                        (blocks.get(ax, y, az), blocks.get(to_x, to_y, to_z))
                        && LightEngine::shape_occludes(from, to, direction as usize)
                    {
                        continue;
                    }
                    self.levels[to_index] = new_level;
                    if new_level > 1 && i32::from(new_level) > distance_to_center(to_x, to_z) {
                        self.queues[new_level as usize].push((
                            to_index as u32,
                            ALL_DIRECTIONS & !(1 << opposite(direction)),
                        ));
                    }
                }
            }
        }
    }

    fn center_sections(&self, sky: bool) -> Box<[LightContainer]> {
        let sections = (self.height / 16) as usize;
        let mut result = Vec::with_capacity(sections);
        for section in 0..sections {
            let mut data = vec![0u8; LightContainer::ARRAY_SIZE].into_boxed_slice();
            let mut uniform = None;
            let mut is_uniform = true;
            for local_y in 0..16 {
                let y = section as i32 * 16 + local_y;
                for local_z in 0..16 {
                    for local_x in 0..16 {
                        let level =
                            self.level(Self::index(REACH + local_x, y, REACH + local_z), sky);
                        let packed = (local_y * 256 + local_z * 16 + local_x) as usize;
                        data[packed >> 1] |= level << (4 * (packed & 1));
                        match uniform {
                            None => uniform = Some(level),
                            Some(value) if value != level => is_uniform = false,
                            Some(_) => {}
                        }
                    }
                }
            }
            result.push(match uniform {
                Some(value) if is_uniform => LightContainer::new_empty(value),
                _ => LightContainer::new(data),
            });
        }
        result.into_boxed_slice()
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_config::lighting::LightingEngineConfig;
    use pumpkin_data::Block;
    use pumpkin_data::dimension::Dimension;
    use pumpkin_util::world_seed::Seed;

    use crate::ProtoChunk;
    use crate::chunk_system::Chunk;
    use crate::chunk_system::generation_cache::Cache;
    use crate::generation::get_world_gen;
    use crate::lighting::LightEngine;

    const FLOOR_Y: i32 = 63;

    /// Chunks -1..=1 with a one block stone floor, chunk (0, 0) in the center.
    fn flat_cache() -> Cache {
        let world_gen = get_world_gen(
            Seed(0),
            Dimension::OVERWORLD,
            false,
            Vec::new(),
            String::new(),
        );
        let mut cache = Cache::new(-1, -1, 3);
        for chunk_x in -1..=1 {
            for chunk_z in -1..=1 {
                let mut chunk = ProtoChunk::new(chunk_x, chunk_z, &world_gen);
                for x in 0..16 {
                    for z in 0..16 {
                        chunk.set_block_state(
                            chunk_x * 16 + x,
                            FLOOR_Y,
                            chunk_z * 16 + z,
                            Block::STONE.default_state,
                        );
                    }
                }
                cache.chunks.push(Chunk::Proto(Box::new(chunk)));
            }
        }
        cache
    }

    fn set(cache: &mut Cache, x: i32, y: i32, z: i32, state: &'static pumpkin_data::BlockState) {
        let index = (((x >> 4) + 1) * 3 + (z >> 4) + 1) as usize;
        let Chunk::Proto(chunk) = &mut cache.chunks[index] else {
            unreachable!();
        };
        chunk.set_block_state(x, y, z, state);
    }

    fn light(cache: &Cache, x: i32, y: i32, z: i32) -> (u8, u8) {
        let Chunk::Proto(chunk) = &cache.chunks[4] else {
            unreachable!();
        };
        let section = ((y - chunk.bottom_y() as i32) >> 4) as usize;
        let (x, y, z) = ((x & 15) as usize, (y & 15) as usize, (z & 15) as usize);
        (
            chunk.light.sky_light[section].get(x, y, z),
            chunk.light.block_light[section].get(x, y, z),
        )
    }

    fn light_cache(cache: &mut Cache) {
        LightEngine::new().initialize_light(cache, &LightingEngineConfig::Default, true);
    }

    /// Vanilla only keeps sky light at 15 above the first dampening block of a column. Below a
    /// leaf canopy every block costs at least one level, so the light is not the straight-down
    /// 14 of a "15 minus the dampening above" column.
    #[test]
    fn sky_light_under_canopy_follows_vanilla_propagation() {
        let mut cache = flat_cache();
        for x in 6..=10 {
            for z in 6..=10 {
                set(&mut cache, x, 70, z, Block::OAK_LEAVES.default_state);
            }
        }
        light_cache(&mut cache);

        // Through the leaves: 15 above, 14 in the leaf, 13 one block below.
        assert_eq!(light(&cache, 8, 69, 8).0, 13);
        // Lower down the open column three blocks away (x = 5) is brighter: 15 - 3.
        assert_eq!(light(&cache, 8, 66, 8).0, 12);
        assert_eq!(light(&cache, 8, FLOOR_Y + 1, 8).0, 12);
        // Next to the canopy the column is a source.
        assert_eq!(light(&cache, 5, FLOOR_Y + 1, 8).0, 15);
        // Below the floor no light gets in.
        assert_eq!(light(&cache, 8, FLOOR_Y - 1, 8).0, 0);
    }

    /// A bottom slab lets no sky light through its full bottom face, though it dampens
    /// nothing; vanilla checks the block shapes for that.
    #[test]
    fn bottom_slab_roof_blocks_sky_light_by_shape() {
        let mut cache = flat_cache();
        for x in 6..=10 {
            for z in 6..=10 {
                set(&mut cache, x, 70, z, Block::STONE_SLAB.default_state);
            }
        }
        light_cache(&mut cache);

        // The slab is the lowest sky source; the light below comes in from the side.
        assert_eq!(light(&cache, 8, 70, 8).0, 15);
        assert_eq!(light(&cache, 8, 69, 8).0, 12);
    }

    /// A light source in a neighboring chunk lights the center chunk across the border,
    /// further than the single block of the neighbor next to the border.
    #[test]
    fn block_light_from_neighbor_chunk_crosses_the_border() {
        let mut cache = flat_cache();
        // Torch (emission 14) three blocks into chunk x = 1.
        set(&mut cache, 18, FLOOR_Y + 1, 8, Block::TORCH.default_state);
        light_cache(&mut cache);

        assert_eq!(light(&cache, 15, FLOOR_Y + 1, 8).1, 11);
        assert_eq!(light(&cache, 10, FLOOR_Y + 1, 8).1, 6);
        assert_eq!(light(&cache, 4, FLOOR_Y + 1, 8).1, 0);
    }
}
