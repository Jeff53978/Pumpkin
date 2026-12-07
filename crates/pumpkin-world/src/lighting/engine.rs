use crate::chunk_system::Chunk;
use crate::chunk_system::generation_cache::Cache;
use crate::generation::height_limit::HeightLimitView;
use crate::generation::proto_chunk::GenerationCache;
use crate::lighting::initial::InitialLight;
use crate::lighting::storage::{get_block_light, get_sky_light, set_block_light, set_sky_light};
use pumpkin_config::lighting::LightingEngineConfig;
use pumpkin_data::light_occlusion::{
    face_shape_occludes, is_empty_light_shape, light_occlusion_face,
};
use pumpkin_data::{BlockDirection, BlockState, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use std::collections::VecDeque;

use crate::ProtoChunk;

pub trait LightProvider {
    fn get_light(cache: &Cache, pos: BlockPos) -> u8;
    fn set_light(cache: &mut Cache, pos: BlockPos, level: u8);
    fn get_light_proto(
        chunk: &ProtoChunk,
        section_idx: usize,
        lx: usize,
        ly: usize,
        lz: usize,
    ) -> u8;
    fn set_light_proto(
        chunk: &mut ProtoChunk,
        section_idx: usize,
        lx: usize,
        ly: usize,
        lz: usize,
        level: u8,
    );
    fn propagate_level(current_level: u8, opacity: u8, dir: BlockDirection) -> u8;
}

pub struct BlockLightProvider;
impl LightProvider for BlockLightProvider {
    #[inline]
    fn get_light(cache: &Cache, pos: BlockPos) -> u8 {
        get_block_light(cache, pos)
    }
    #[inline]
    fn set_light(cache: &mut Cache, pos: BlockPos, level: u8) {
        set_block_light(cache, pos, level);
    }
    #[inline]
    fn get_light_proto(
        chunk: &ProtoChunk,
        section_idx: usize,
        lx: usize,
        ly: usize,
        lz: usize,
    ) -> u8 {
        chunk
            .light
            .block_light
            .get(section_idx)
            .map_or(0, |c| c.get(lx, ly, lz))
    }
    #[inline]
    fn set_light_proto(
        chunk: &mut ProtoChunk,
        section_idx: usize,
        lx: usize,
        ly: usize,
        lz: usize,
        level: u8,
    ) {
        if let Some(c) = chunk.light.block_light.get_mut(section_idx) {
            c.set(lx, ly, lz, level);
        }
    }
    #[inline]
    fn propagate_level(current_level: u8, opacity: u8, _dir: BlockDirection) -> u8 {
        current_level.saturating_sub(opacity.max(1))
    }
}

pub struct SkyLightProvider;
impl LightProvider for SkyLightProvider {
    #[inline]
    fn get_light(cache: &Cache, pos: BlockPos) -> u8 {
        get_sky_light(cache, pos)
    }
    #[inline]
    fn set_light(cache: &mut Cache, pos: BlockPos, level: u8) {
        set_sky_light(cache, pos, level);
    }
    #[inline]
    fn get_light_proto(
        chunk: &ProtoChunk,
        section_idx: usize,
        lx: usize,
        ly: usize,
        lz: usize,
    ) -> u8 {
        chunk
            .light
            .sky_light
            .get(section_idx)
            .map_or(15, |c| c.get(lx, ly, lz))
    }
    #[inline]
    fn set_light_proto(
        chunk: &mut ProtoChunk,
        section_idx: usize,
        lx: usize,
        ly: usize,
        lz: usize,
        level: u8,
    ) {
        if let Some(c) = chunk.light.sky_light.get_mut(section_idx) {
            c.set(lx, ly, lz, level);
        }
    }
    #[inline]
    fn propagate_level(current_level: u8, opacity: u8, dir: BlockDirection) -> u8 {
        if current_level == 15 && dir == BlockDirection::Down && opacity == 0 {
            return 15;
        }

        current_level.saturating_sub(opacity.max(1))
    }
}

#[derive(Clone, Copy)]
pub struct PropagationEntry {
    pos: BlockPos,
    skip_direction: Option<BlockDirection>,
}

pub struct VisitedBitSet {
    bits: Vec<u64>,
    dirty_words: Vec<usize>,
    min_x: i32,
    min_y: i32,
    min_z: i32,
    size_x: usize,
    size_y: usize,
    size_z: usize,
}

impl Default for VisitedBitSet {
    fn default() -> Self {
        Self::new()
    }
}

impl VisitedBitSet {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bits: Vec::new(),
            dirty_words: Vec::new(),
            min_x: 0,
            min_y: 0,
            min_z: 0,
            size_x: 0,
            size_y: 0,
            size_z: 0,
        }
    }

    pub fn ensure_capacity(
        &mut self,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        size_x: usize,
        size_y: usize,
        size_z: usize,
    ) {
        self.min_x = min_x;
        self.min_y = min_y;
        self.min_z = min_z;
        self.size_x = size_x;
        self.size_y = size_y;
        self.size_z = size_z;
        let total = size_x * size_y * size_z;
        let words = total.div_ceil(64);
        if self.bits.len() == words {
            self.clear();
        } else {
            self.dirty_words.clear();
            self.bits.clear();
            self.bits.resize(words, 0);
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        for &word in &self.dirty_words {
            self.bits[word] = 0;
        }
        self.dirty_words.clear();
    }

    #[inline]
    pub fn test_and_set(&mut self, x: i32, y: i32, z: i32) -> bool {
        let lx = (x - self.min_x) as usize;
        let ly = (y - self.min_y) as usize;
        let lz = (z - self.min_z) as usize;
        if lx >= self.size_x || ly >= self.size_y || lz >= self.size_z {
            return false;
        }
        let idx = (ly * self.size_z + lz) * self.size_x + lx;
        let word = idx >> 6;
        let mask = 1u64 << (idx & 63);
        if let Some(w) = self.bits.get_mut(word) {
            let prev = *w;
            if prev & mask != 0 {
                return false;
            }
            if prev == 0 {
                self.dirty_words.push(word);
            }
            *w = prev | mask;
            true
        } else {
            false
        }
    }

    #[inline]
    #[must_use]
    pub fn is_visited(&self, x: i32, y: i32, z: i32) -> bool {
        let lx = (x - self.min_x) as usize;
        let ly = (y - self.min_y) as usize;
        let lz = (z - self.min_z) as usize;
        if lx >= self.size_x || ly >= self.size_y || lz >= self.size_z {
            return true;
        }
        let idx = (ly * self.size_z + lz) * self.size_x + lx;
        let word = idx >> 6;
        let mask = 1u64 << (idx & 63);
        if let Some(&w) = self.bits.get(word) {
            (w & mask) != 0
        } else {
            true
        }
    }
}

pub struct LightPropagator<P: LightProvider> {
    pub(crate) queue: VecDeque<PropagationEntry>,
    pub(crate) visited: VisitedBitSet,
    pub(crate) decrease_queue: VecDeque<(BlockPos, u8)>,
    _marker: std::marker::PhantomData<P>,
}

impl<P: LightProvider> LightPropagator<P> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: VecDeque::with_capacity(8192),
            visited: VisitedBitSet::new(),
            decrease_queue: VecDeque::new(),
            _marker: std::marker::PhantomData,
        }
    }

    pub fn clear(&mut self) {
        self.queue.clear();
        self.visited.clear();
        self.decrease_queue.clear();
    }

    pub fn propagate(&mut self, cache: &mut Cache) {
        let min_x = cache.x * 16;
        let min_z = cache.z * 16;
        let max_x = min_x + cache.size * 16;
        let max_z = min_z + cache.size * 16;
        self.propagate_with_bounds(cache, min_x, max_x, min_z, max_z);
    }

    #[expect(clippy::too_many_lines)]
    pub fn propagate_with_bounds(
        &mut self,
        cache: &mut Cache,
        min_x: i32,
        max_x: i32,
        min_z: i32,
        max_z: i32,
    ) {
        if self.queue.is_empty() {
            return;
        }
        let cache_x = cache.x;
        let cache_z = cache.z;
        let cache_size = cache.size;
        let min_y = cache.bottom_y() as i32;
        let max_y = min_y + cache.height() as i32;

        let size_x = (max_x - min_x).max(0) as usize;
        let size_z = (max_z - min_z).max(0) as usize;
        let size_y = (max_y - min_y) as usize;
        self.visited
            .ensure_capacity(min_x, min_y, min_z, size_x, size_y, size_z);

        let mut last_id = BlockStateId::AIR;
        let mut last_op = 0u8;

        while let Some(entry) = self.queue.pop_front() {
            let pos = entry.pos;

            let current_light = P::get_light(cache, pos);
            if current_light <= 1 {
                continue;
            }

            for dir in BlockDirection::all() {
                if let Some(skip_dir) = entry.skip_direction
                    && dir == skip_dir
                {
                    continue;
                }

                let neighbor_pos = pos.offset(dir.to_offset());
                let nx = neighbor_pos.0.x;
                let ny = neighbor_pos.0.y;
                let nz = neighbor_pos.0.z;

                if self.visited.is_visited(nx, ny, nz) {
                    continue;
                }

                if ny < min_y || ny >= max_y {
                    continue;
                }

                let rel_x = (nx >> 4) - cache_x;
                let rel_z = (nz >> 4) - cache_z;
                if rel_x < 0 || rel_x >= cache_size || rel_z < 0 || rel_z >= cache_size {
                    continue;
                }

                let chunk_idx = (rel_x * cache_size + rel_z) as usize;
                let local_x = (nx & 15) as usize;
                let local_z = (nz & 15) as usize;

                let section_idx = ((ny - min_y) >> 4) as usize;
                let local_y = (ny & 15) as usize;

                let max_possible = if current_light == 15 && dir == BlockDirection::Down {
                    15
                } else {
                    current_light - 1
                };

                let (opacity, neighbor_light) = match &cache.chunks[chunk_idx] {
                    Chunk::Proto(c) => {
                        let light = P::get_light_proto(c, section_idx, local_x, local_y, local_z);
                        if light >= max_possible {
                            continue;
                        }
                        let local_y_proto = ny - min_y;
                        let state_id =
                            c.get_block_state_raw(local_x as i32, local_y_proto, local_z as i32);
                        let op = if state_id == last_id {
                            last_op
                        } else if state_id == BlockStateId::AIR {
                            0
                        } else {
                            last_id = state_id;
                            let s = state_id.to_state();
                            last_op = if s.can_occlude() {
                                s.opacity.max(1)
                            } else {
                                s.opacity
                            };
                            last_op
                        };
                        (op, light)
                    }
                    Chunk::Level(lvl) => {
                        let light = P::get_light(cache, neighbor_pos);
                        if light >= max_possible {
                            continue;
                        }
                        let state_id = lvl
                            .section
                            .get_block_absolute_y(local_x, ny, local_z)
                            .unwrap_or(BlockStateId::AIR);
                        let op = if state_id == last_id {
                            last_op
                        } else if state_id == BlockStateId::AIR {
                            0
                        } else {
                            last_id = state_id;
                            let s = state_id.to_state();
                            last_op = if s.can_occlude() {
                                s.opacity.max(1)
                            } else {
                                s.opacity
                            };
                            last_op
                        };
                        (op, light)
                    }
                };

                let new_level = P::propagate_level(current_light, opacity, dir);

                if new_level > neighbor_light {
                    match &mut cache.chunks[chunk_idx] {
                        Chunk::Proto(c) => {
                            P::set_light_proto(
                                c,
                                section_idx,
                                local_x,
                                local_y,
                                local_z,
                                new_level,
                            );
                        }
                        Chunk::Level(_) => {
                            P::set_light(cache, neighbor_pos, new_level);
                        }
                    }

                    if new_level > 1 && self.visited.test_and_set(nx, ny, nz) {
                        self.queue.push_back(PropagationEntry {
                            pos: neighbor_pos,
                            skip_direction: Some(dir.opposite()),
                        });
                    }
                }
            }
        }
    }

    pub fn process_decrease_queue(&mut self, cache: &mut Cache) {
        let cache_x = cache.x;
        let cache_z = cache.z;
        let cache_size = cache.size;

        while let Some((pos, old_val)) = self.decrease_queue.pop_front() {
            for dir in BlockDirection::all() {
                let neighbor_pos = pos.offset(dir.to_offset());

                let (cx, _rel) = neighbor_pos.chunk_and_chunk_relative_position();
                let rel_x = cx.x - cache_x;
                let rel_z = cx.y - cache_z;

                if rel_x < 0 || rel_x >= cache_size || rel_z < 0 || rel_z >= cache_size {
                    continue;
                }

                let neighbor_light = P::get_light(cache, neighbor_pos);
                if neighbor_light == 0 {
                    continue;
                }

                let state = cache.get_block_state(&neighbor_pos.0).to_state();
                let opacity = if state.can_occlude() {
                    state.opacity.max(1)
                } else {
                    state.opacity
                };

                let predicted = P::propagate_level(old_val, opacity, dir);

                if neighbor_light == predicted || neighbor_light < old_val {
                    P::set_light(cache, neighbor_pos, 0);
                    self.decrease_queue
                        .push_back((neighbor_pos, neighbor_light));
                } else if neighbor_light >= old_val {
                    let nx = neighbor_pos.0.x;
                    let ny = neighbor_pos.0.y;
                    let nz = neighbor_pos.0.z;
                    self.queue.push_back(PropagationEntry {
                        pos: neighbor_pos,
                        skip_direction: None,
                    });
                    self.visited.test_and_set(nx, ny, nz);
                }
            }
        }

        self.propagate(cache);
    }
}

pub type BlockLightPropagator = LightPropagator<BlockLightProvider>;
pub type SkyLightPropagator = LightPropagator<SkyLightProvider>;

impl<P: LightProvider> Default for LightPropagator<P> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct LightEngine {
    block_light: BlockLightPropagator,
    sky_light: SkyLightPropagator,
    initial: InitialLight,
}

impl LightEngine {
    #[must_use]
    pub fn new() -> Self {
        Self {
            block_light: BlockLightPropagator::new(),
            sky_light: SkyLightPropagator::new(),
            initial: InitialLight::new(),
        }
    }

    pub fn initialize_light(
        &mut self,
        cache: &mut Cache,
        config: &LightingEngineConfig,
        has_skylight: bool,
    ) {
        if *config != LightingEngineConfig::Default {
            return;
        }

        let should_skip = {
            let center_chunk = cache.get_center_chunk();
            center_chunk.stage >= crate::chunk_system::chunk_state::StagedChunkEnum::Lighting
        };
        if should_skip {
            return;
        }

        self.initial.light_center_chunk(cache, has_skylight);
    }

    pub fn update_block_light(
        &mut self,
        cache: &mut Cache,
        pos: BlockPos,
        old_luminance: u8,
        new_luminance: u8,
    ) {
        if old_luminance > new_luminance {
            let current_light = get_block_light(cache, pos);
            if current_light > 0 {
                self.block_light
                    .decrease_queue
                    .push_back((pos, current_light));
                set_block_light(cache, pos, 0);
            }
        }

        if new_luminance > 0 {
            set_block_light(cache, pos, new_luminance);
            if self
                .block_light
                .visited
                .test_and_set(pos.0.x, pos.0.y, pos.0.z)
            {
                self.block_light.queue.push_back(PropagationEntry {
                    pos,
                    skip_direction: None,
                });
            }
        }
    }

    pub fn run_light_updates(&mut self, cache: &mut Cache) {
        if !self.block_light.decrease_queue.is_empty() {
            self.block_light.process_decrease_queue(cache);
        }
        if !self.block_light.queue.is_empty() {
            self.block_light.propagate(cache);
            self.block_light.visited.clear();
        }
        if !self.sky_light.decrease_queue.is_empty() {
            self.sky_light.process_decrease_queue(cache);
        }
        if !self.sky_light.queue.is_empty() {
            self.sky_light.propagate(cache);
            self.sky_light.visited.clear();
        }
    }

    /// Checks if a block state has an empty shape for light occlusion, matching vanilla `LightEngine.isEmptyShape`.
    #[inline]
    #[must_use]
    pub fn is_empty_shape(state: &BlockState) -> bool {
        !state.can_occlude() || is_empty_light_shape(state.id)
    }

    /// Vanilla `LightEngine.shapeOccludes`: the faces of the two blocks together close the
    /// side that light crosses going `direction` (a `Direction.get3DDataValue`).
    #[must_use]
    pub fn shape_occludes(from: BlockStateId, to: BlockStateId, direction: usize) -> bool {
        face_shape_occludes(
            light_occlusion_face(from, direction),
            light_occlusion_face(to, direction ^ 1),
        )
    }

    /// Vanilla `ChunkSkyLightSources.isEdgeOccluded`: sky light can't pass down from `top`
    /// into `bottom`.
    #[must_use]
    pub fn is_edge_occluded(top: BlockStateId, bottom: BlockStateId) -> bool {
        bottom.to_state().opacity != 0
            || face_shape_occludes(
                light_occlusion_face(top, BlockDirection::Down as usize),
                light_occlusion_face(bottom, BlockDirection::Up as usize),
            )
    }

    /// Checks if two block states have different light properties, matching vanilla `LightEngine.hasDifferentLightProperties`.
    #[inline]
    #[must_use]
    pub fn has_different_light_properties(old_state: &BlockState, new_state: &BlockState) -> bool {
        if std::ptr::eq(old_state, new_state) || old_state.id == new_state.id {
            return false;
        }

        old_state.opacity != new_state.opacity
            || old_state.luminance != new_state.luminance
            || !is_empty_light_shape(old_state.id)
            || !is_empty_light_shape(new_state.id)
    }

    /// Returns the minimum light dampening for this block state, matching vanilla `LightEngine.getOpacity`.
    #[inline]
    #[must_use]
    pub const fn get_opacity(state: &BlockState) -> u8 {
        if state.opacity > 1 { state.opacity } else { 1 }
    }

    /// Calculates the light dampening between two blocks, matching vanilla `LightEngine.getLightDampeningInto`.
    #[inline]
    #[must_use]
    pub fn get_light_dampening_into(
        from_state: &BlockState,
        to_state: &BlockState,
        direction: BlockDirection,
        simple_opacity: u8,
    ) -> u8 {
        if Self::is_empty_shape(from_state) && Self::is_empty_shape(to_state) {
            return simple_opacity;
        }
        if Self::shape_occludes(from_state.id, to_state.id, direction as usize) {
            16
        } else {
            simple_opacity
        }
    }
}

impl Default for LightEngine {
    fn default() -> Self {
        Self::new()
    }
}
