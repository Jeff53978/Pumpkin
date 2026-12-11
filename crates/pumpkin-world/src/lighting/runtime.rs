use crate::chunk::io::Dirtiable;
use crate::chunk::palette::BlockPalette;
use crate::level::{Level, SyncChunk};
use crate::lighting::LightEngine;
use pumpkin_config::lighting::LightingEngineConfig;
use pumpkin_data::{BlockDirection, BlockState, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use rustc_hash::FxHashSet;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

const MAX_LEVEL: u8 = 15;
const ALL_DIRECTIONS: u8 = 0b11_1111;

const fn without(directions: u8, direction: BlockDirection) -> u8 {
    directions & !(1 << direction as u8)
}

/// Vanilla `LightEngine.QueueEntry`: a level and the directions to propagate it in.
#[derive(Clone, Copy)]
struct QueueEntry {
    pos: BlockPos,
    level: u8,
    directions: u8,
    /// Vanilla `FLAG_INCREASE_FROM_EMISSION`: the level is stored when the entry is handled.
    from_emission: bool,
}

/// Vanilla `PULL_LIGHT_IN_ENTRY`: makes the neighbors propagate back into a checked block.
const fn pull_light_in(pos: BlockPos) -> QueueEntry {
    QueueEntry {
        pos,
        level: 1,
        directions: ALL_DIRECTIONS,
        from_emission: false,
    }
}

#[derive(Default)]
struct Queues {
    decrease: VecDeque<QueueEntry>,
    increase: VecDeque<QueueEntry>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LightLayer {
    Block,
    Sky,
}

/// Chunk access for one batch of light updates, with vanilla's two chunk cache.
struct Access<'a> {
    level: &'a Level,
    min_y: i32,
    max_y: i32,
    cache: [Option<(Vector2<i32>, Option<SyncChunk>)>; 2],
}

impl<'a> Access<'a> {
    const fn new(level: &'a Level, min_y: i32, max_y: i32) -> Self {
        Self {
            level,
            min_y,
            max_y,
            cache: [None, None],
        }
    }

    /// Vanilla `LightEngine.getChunk`.
    /// Borrowed from the cache: this runs for every block touched, too often to count references.
    fn chunk(&mut self, chunk_pos: Vector2<i32>) -> Option<&SyncChunk> {
        let hit = |entry: &Option<(Vector2<i32>, Option<SyncChunk>)>| {
            entry.as_ref().is_some_and(|(pos, _)| *pos == chunk_pos)
        };
        let slot = if hit(&self.cache[0]) {
            0
        } else if hit(&self.cache[1]) {
            1
        } else {
            let chunk = self
                .level
                .loaded_chunks
                .get(&chunk_pos)
                .map(|chunk| chunk.value().clone());
            self.cache[1] = self.cache[0].take();
            self.cache[0] = Some((chunk_pos, chunk));
            0
        };
        self.cache[slot].as_ref()?.1.as_ref()
    }

    /// Vanilla `getState`: blocks in unloaded chunks act as bedrock (`None`).
    fn state(&mut self, pos: &BlockPos) -> Option<&'static BlockState> {
        let (chunk_pos, relative) = pos.chunk_and_chunk_relative_position();
        let chunk = self.chunk(chunk_pos)?;
        Some(
            chunk
                .section
                .get_block_absolute_y(relative.x as usize, relative.y, relative.z as usize)
                .map_or(pumpkin_data::Block::AIR.default_state, |id| id.to_state()),
        )
    }

    fn state_id(&mut self, pos: &BlockPos) -> Option<BlockStateId> {
        self.state(pos).map(|state| state.id)
    }

    /// Vanilla `getOpacity`.
    fn opacity(&mut self, pos: &BlockPos) -> u8 {
        self.state(pos)
            .map_or(MAX_LEVEL, |state| state.opacity.max(1))
    }

    fn emission(&mut self, pos: &BlockPos) -> u8 {
        self.state(pos).map_or(0, |state| state.luminance)
    }

    /// Vanilla `storingLightForSection`.
    fn stores_light(&mut self, pos: &BlockPos) -> bool {
        (self.min_y..self.max_y).contains(&pos.0.y)
            && self
                .chunk(pos.chunk_and_chunk_relative_position().0)
                .is_some()
    }

    fn get(&mut self, layer: LightLayer, pos: &BlockPos) -> u8 {
        let (chunk_pos, relative) = pos.chunk_and_chunk_relative_position();
        let Some(chunk) = self.chunk(chunk_pos) else {
            return 0;
        };
        let y = (relative.y - chunk.section.min_y) as usize;
        let light = chunk
            .light_engine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sections = match layer {
            LightLayer::Block => &light.block_light,
            LightLayer::Sky => &light.sky_light,
        };
        sections.get(y / BlockPalette::SIZE).map_or(0, |section| {
            section.get(
                relative.x as usize,
                y % BlockPalette::SIZE,
                relative.z as usize,
            )
        })
    }

    fn set(&mut self, layer: LightLayer, pos: &BlockPos, value: u8) {
        let (chunk_pos, relative) = pos.chunk_and_chunk_relative_position();
        let Some(chunk) = self.chunk(chunk_pos) else {
            return;
        };
        let y = (relative.y - chunk.section.min_y) as usize;
        let mut light = chunk
            .light_engine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sections = match layer {
            LightLayer::Block => &mut light.block_light,
            LightLayer::Sky => &mut light.sky_light,
        };
        let Some(section) = sections.get_mut(y / BlockPalette::SIZE) else {
            return;
        };
        section.set(
            relative.x as usize,
            y % BlockPalette::SIZE,
            relative.z as usize,
            value,
        );
        drop(light);
        if !chunk.is_dirty() {
            chunk.mark_dirty(true);
        }
    }

    /// Vanilla `ChunkSkyLightSources`: every block at or above the returned y is a sky source.
    /// Sources reach down to the first block that dampens light. `None` for unloaded chunks
    /// and `i32::MIN` when the whole column is a source.
    fn lowest_source_y(&mut self, x: i32, z: i32) -> Option<i32> {
        let chunk = self.chunk(Vector2::new(x >> 4, z >> 4))?;
        let (local_x, local_z) = ((x & 15) as usize, (z & 15) as usize);
        let sections = chunk
            .section
            .block_sections
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut top = BlockStateId::AIR;
        for (index, section) in sections.iter().enumerate().rev() {
            if section.has_only_air() {
                top = BlockStateId::AIR;
                continue;
            }
            for local_y in (0..BlockPalette::SIZE).rev() {
                let bottom = section.get(local_x, local_y, local_z);
                if LightEngine::is_edge_occluded(top, bottom) {
                    return Some(
                        chunk.section.min_y + (index * BlockPalette::SIZE + local_y) as i32 + 1,
                    );
                }
                top = bottom;
            }
        }
        Some(i32::MIN)
    }
}

/// Light updates for block changes in a loaded level, ported from vanilla `LightEngine`,
/// `BlockLightEngine` and `SkyLightEngine`.
///
/// Like vanilla's `checkBlock`, a block change only records its position. The queued
/// positions are lit in one batch per tick, off the tick thread, like vanilla's light thread.
pub struct DynamicLightEngine {
    min_y: i32,
    max_y: i32,
    /// Vanilla `blockNodesToCheck`.
    pending: Mutex<FxHashSet<BlockPos>>,
    /// Set while a batch runs, so batches never overlap.
    running: AtomicBool,
}

impl DynamicLightEngine {
    #[must_use]
    pub fn new(min_y: i32, max_y: i32) -> Self {
        Self {
            min_y,
            max_y,
            pending: Mutex::new(FxHashSet::default()),
            running: AtomicBool::new(false),
        }
    }
}

impl DynamicLightEngine {
    /// Vanilla `LevelLightEngine.checkBlock`: queues the changed block for the next batch.
    pub fn update_lighting_at(&self, level: &Arc<Level>, pos: BlockPos) {
        match level.lighting_config {
            LightingEngineConfig::Full => {
                self.set_block_light_level(level, &pos, MAX_LEVEL).ok();
                self.set_sky_light_level(level, &pos, MAX_LEVEL).ok();
            }
            LightingEngineConfig::Dark => {
                self.set_block_light_level(level, &pos, 0).ok();
                self.set_sky_light_level(level, &pos, 0).ok();
            }
            LightingEngineConfig::Default => {
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(pos);
            }
        }
    }

    /// Starts lighting the queued blocks on a Rayon thread, unless a batch is still running;
    /// its leftovers then wait for the next call.
    pub fn schedule_updates(level: &Arc<Level>) {
        let engine = &level.light_engine;
        if engine
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
            || engine.running.swap(true, AtomicOrdering::AcqRel)
        {
            return;
        }
        let level = level.clone();
        rayon::spawn(move || {
            level.light_engine.run_light_updates(&level);
            level
                .light_engine
                .running
                .store(false, AtomicOrdering::Release);
        });
    }

    /// Lights everything still queued, after any running batch, so it is saved with the chunks.
    pub fn flush_updates(&self, level: &Level) {
        while self.running.load(AtomicOrdering::Acquire) {
            std::thread::yield_now();
        }
        self.run_light_updates(level);
    }

    /// Vanilla `LevelLightEngine.runLightUpdates`: the block light engine, then the sky light
    /// engine, each checking every queued block before propagating.
    pub fn run_light_updates(&self, level: &Level) {
        let nodes: Vec<BlockPos> = std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_iter()
        .collect();
        if nodes.is_empty() {
            return;
        }
        let mut access = Access::new(level, self.min_y, self.max_y);
        let mut queues = Queues::default();

        for pos in &nodes {
            Self::check_block_light(&mut access, *pos, &mut queues);
        }
        Self::run_updates(&mut access, LightLayer::Block, &mut queues);

        if level.world_gen.load().dimension().has_skylight {
            for pos in &nodes {
                Self::check_sky_light(&mut access, *pos, &mut queues);
            }
            Self::run_updates(&mut access, LightLayer::Sky, &mut queues);
        }
    }

    /// Vanilla `BlockLightEngine.checkNode`.
    fn check_block_light(access: &mut Access, pos: BlockPos, queues: &mut Queues) {
        if !access.stores_light(&pos) {
            return;
        }
        let emission = access.emission(&pos);
        let old_level = access.get(LightLayer::Block, &pos);
        if emission < old_level {
            access.set(LightLayer::Block, &pos, 0);
            queues.decrease.push_back(QueueEntry {
                pos,
                level: old_level,
                directions: ALL_DIRECTIONS,
                from_emission: false,
            });
        } else {
            queues.decrease.push_back(pull_light_in(pos));
        }
        if emission > 0 {
            queues.increase.push_back(QueueEntry {
                pos,
                level: emission,
                directions: ALL_DIRECTIONS,
                from_emission: true,
            });
        }
    }

    /// Vanilla `SkyLightEngine.checkNode`.
    fn check_sky_light(access: &mut Access, pos: BlockPos, queues: &mut Queues) {
        let (x, y, z) = (pos.0.x, pos.0.y, pos.0.z);
        let Some(lowest_source_y) = access.lowest_source_y(x, z) else {
            return;
        };
        Self::remove_sources_below(access, x, z, lowest_source_y, queues);
        Self::add_sources_above(access, x, z, lowest_source_y, queues);

        if !access.stores_light(&pos) {
            return;
        }
        if y >= lowest_source_y {
            let directions = without(ALL_DIRECTIONS, BlockDirection::Up);
            queues.decrease.push_back(QueueEntry {
                pos,
                level: MAX_LEVEL,
                directions,
                from_emission: false,
            });
            queues.increase.push_back(QueueEntry {
                pos,
                level: MAX_LEVEL,
                directions,
                from_emission: false,
            });
        } else {
            let old_level = access.get(LightLayer::Sky, &pos);
            if old_level > 0 {
                access.set(LightLayer::Sky, &pos, 0);
                queues.decrease.push_back(QueueEntry {
                    pos,
                    level: old_level,
                    directions: ALL_DIRECTIONS,
                    from_emission: false,
                });
            } else {
                queues.decrease.push_back(pull_light_in(pos));
            }
        }
    }

    /// Vanilla `SkyLightEngine.removeSourcesBelow`: blocks that were sources before the change
    /// lose their light, down to the first block that wasn't one.
    fn remove_sources_below(
        access: &mut Access,
        x: i32,
        z: i32,
        lowest_source_y: i32,
        queues: &mut Queues,
    ) {
        if lowest_source_y <= access.min_y {
            return;
        }
        for y in (access.min_y..lowest_source_y.min(access.max_y)).rev() {
            let pos = BlockPos::new(x, y, z);
            if access.get(LightLayer::Sky, &pos) != MAX_LEVEL {
                return;
            }
            access.set(LightLayer::Sky, &pos, 0);
            queues.decrease.push_back(QueueEntry {
                pos,
                level: MAX_LEVEL,
                directions: if y == lowest_source_y - 1 {
                    ALL_DIRECTIONS
                } else {
                    without(ALL_DIRECTIONS, BlockDirection::Up)
                },
                from_emission: false,
            });
        }
    }

    /// Vanilla `SkyLightEngine.addSourcesAbove`: blocks that became sources get full light and
    /// spread it down and to neighbor columns whose sources stop higher up.
    fn add_sources_above(
        access: &mut Access,
        x: i32,
        z: i32,
        lowest_source_y: i32,
        queues: &mut Queues,
    ) {
        let mut neighbor = |x, z| access.lowest_source_y(x, z).unwrap_or(i32::MIN);
        let neighbor_lowest_source_y = neighbor(x - 1, z)
            .max(neighbor(x + 1, z))
            .max(neighbor(x, z - 1))
            .max(neighbor(x, z + 1));
        for y in lowest_source_y.max(access.min_y)..access.max_y {
            let pos = BlockPos::new(x, y, z);
            if access.get(LightLayer::Sky, &pos) == MAX_LEVEL {
                return;
            }
            access.set(LightLayer::Sky, &pos, MAX_LEVEL);
            if y < neighbor_lowest_source_y || y == lowest_source_y {
                queues.increase.push_back(QueueEntry {
                    pos,
                    level: MAX_LEVEL,
                    directions: without(ALL_DIRECTIONS, BlockDirection::Up),
                    from_emission: false,
                });
            }
        }
    }

    /// Vanilla `LightEngine.runLightUpdates`: all decreases first, then all increases.
    fn run_updates(access: &mut Access, layer: LightLayer, queues: &mut Queues) {
        while let Some(entry) = queues.decrease.pop_front() {
            Self::propagate_decrease(access, layer, entry, queues);
        }
        while let Some(entry) = queues.increase.pop_front() {
            let mut from_level = access.get(layer, &entry.pos);
            if entry.from_emission && from_level < entry.level {
                access.set(layer, &entry.pos, entry.level);
                from_level = entry.level;
            }
            if from_level == entry.level {
                Self::propagate_increase(access, layer, entry, queues);
            }
        }
    }

    /// Vanilla `propagateIncrease`.
    fn propagate_increase(
        access: &mut Access,
        layer: LightLayer,
        entry: QueueEntry,
        queues: &mut Queues,
    ) {
        for direction in BlockDirection::all() {
            if entry.directions & (1 << direction as u8) == 0 {
                continue;
            }
            let to = entry.pos.offset(direction.to_offset());
            if !access.stores_light(&to) {
                continue;
            }
            let to_level = access.get(layer, &to);
            if entry.level - 1 <= to_level {
                continue;
            }
            let opacity = access.opacity(&to);
            if opacity >= entry.level {
                continue;
            }
            let new_level = entry.level - opacity;
            if new_level <= to_level {
                continue;
            }
            if let (Some(from), Some(to_state)) =
                (access.state_id(&entry.pos), access.state_id(&to))
                && LightEngine::shape_occludes(from, to_state, direction as usize)
            {
                continue;
            }
            access.set(layer, &to, new_level);
            if new_level > 1 {
                queues.increase.push_back(QueueEntry {
                    pos: to,
                    level: new_level,
                    directions: without(ALL_DIRECTIONS, direction.opposite()),
                    from_emission: false,
                });
            }
        }
    }

    /// Vanilla `propagateDecrease`. Neighbors that got their light from the removed level go
    /// dark; brighter ones propagate back into the gap.
    fn propagate_decrease(
        access: &mut Access,
        layer: LightLayer,
        entry: QueueEntry,
        queues: &mut Queues,
    ) {
        for direction in BlockDirection::all() {
            if entry.directions & (1 << direction as u8) == 0 {
                continue;
            }
            let to = entry.pos.offset(direction.to_offset());
            if !access.stores_light(&to) {
                continue;
            }
            let to_level = access.get(layer, &to);
            if to_level == 0 {
                continue;
            }
            let back = direction.opposite();
            if to_level < entry.level {
                let emission = match layer {
                    LightLayer::Block => access.emission(&to),
                    LightLayer::Sky => 0,
                };
                access.set(layer, &to, 0);
                if emission < to_level {
                    queues.decrease.push_back(QueueEntry {
                        pos: to,
                        level: to_level,
                        directions: without(ALL_DIRECTIONS, back),
                        from_emission: false,
                    });
                }
                if emission > 0 {
                    queues.increase.push_back(QueueEntry {
                        pos: to,
                        level: emission,
                        directions: ALL_DIRECTIONS,
                        from_emission: true,
                    });
                }
            } else {
                queues.increase.push_back(QueueEntry {
                    pos: to,
                    level: to_level,
                    directions: 1 << back as u8,
                    from_emission: false,
                });
            }
        }
    }

    pub fn get_block_light_level_sync(&self, level: &Level, position: &BlockPos) -> Option<u8> {
        let (chunk_pos, relative) = position.chunk_and_chunk_relative_position();

        level.read_chunk_sync(&chunk_pos, |chunk| {
            let section_idx = (relative.y - chunk.section.min_y) as usize / 16;
            let light_engine = chunk.light_engine.lock().ok()?;

            light_engine
                .block_light
                .get(section_idx)?
                .get(
                    relative.x as usize,
                    (relative.y - chunk.section.min_y) as usize % 16,
                    relative.z as usize,
                )
                .into()
        })?
    }

    pub fn get_sky_light_level_sync(&self, level: &Level, position: &BlockPos) -> u8 {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        level
            .read_chunk_sync(&chunk_coordinate, |chunk| {
                let section_index =
                    (relative.y - chunk.section.min_y) as usize / BlockPalette::SIZE;

                let light_engine = chunk
                    .light_engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Bounds check for section index (lock the light engine)
                if section_index >= light_engine.sky_light.len() {
                    return 15;
                }

                light_engine.sky_light[section_index].get(
                    relative.x as usize,
                    (relative.y - chunk.section.min_y) as usize % BlockPalette::SIZE,
                    relative.z as usize,
                )
            })
            .unwrap_or(0)
    }

    pub fn get_block_light_level(&self, level: &Arc<Level>, position: &BlockPos) -> Option<u8> {
        let (chunk_pos, relative) = position.chunk_and_chunk_relative_position();

        level
            .read_chunk_sync(&chunk_pos, |chunk| {
                let section_idx = (relative.y - chunk.section.min_y) as usize / 16;
                chunk
                    .light_engine
                    .lock()
                    .ok()?
                    .block_light
                    .get(section_idx)
                    .map(|section| {
                        section.get(
                            relative.x as usize,
                            (relative.y - chunk.section.min_y) as usize % 16,
                            relative.z as usize,
                        )
                    })
            })
            .flatten()
    }

    pub fn set_block_light_level(
        &self,
        level: &Arc<Level>,
        position: &BlockPos,
        light_level: u8,
    ) -> Result<(), String> {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        level.read_chunk_sync(&chunk_coordinate, |chunk| {
            let section_index = (relative.y - chunk.section.min_y) as usize / BlockPalette::SIZE;
            {
                let mut light_engine = chunk
                    .light_engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if section_index >= light_engine.block_light.len() {
                    return Err("Invalid section index".to_string());
                }
                let relative_y = (relative.y - chunk.section.min_y) as usize % BlockPalette::SIZE;
                light_engine.block_light[section_index].set(
                    relative.x as usize,
                    relative_y,
                    relative.z as usize,
                    light_level,
                );
            };
            // Mark chunk as dirty so lighting changes are saved to disk
            if !chunk.is_dirty() {
                chunk.mark_dirty(true);
            }
            Ok(())
        });
        Ok(())
    }

    pub fn get_sky_light_level(&self, level: &Arc<Level>, position: &BlockPos) -> u8 {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        level
            .read_chunk_sync(&chunk_coordinate, |chunk| {
                let section_index =
                    (relative.y - chunk.section.min_y) as usize / BlockPalette::SIZE;

                let light_engine = chunk
                    .light_engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Bounds check for section index (lock the light engine)
                if section_index >= light_engine.sky_light.len() {
                    return 15;
                }

                light_engine.sky_light[section_index].get(
                    relative.x as usize,
                    (relative.y - chunk.section.min_y) as usize % BlockPalette::SIZE,
                    relative.z as usize,
                )
            })
            .unwrap_or(0)
    }

    pub fn set_sky_light_level(
        &self,
        level: &Arc<Level>,
        position: &BlockPos,
        light_level: u8,
    ) -> Result<(), String> {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        level.read_chunk_sync(&chunk_coordinate, |chunk| {
            let section_index = (relative.y - chunk.section.min_y) as usize / BlockPalette::SIZE;
            {
                let mut light_engine = chunk
                    .light_engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if section_index >= light_engine.sky_light.len() {
                    return Err("Invalid section index".to_string());
                }
                let relative_y = (relative.y - chunk.section.min_y) as usize % BlockPalette::SIZE;
                light_engine.sky_light[section_index].set(
                    relative.x as usize,
                    relative_y,
                    relative.z as usize,
                    light_level,
                );
            };
            // Mark chunk as dirty so lighting changes are saved to disk
            if !chunk.is_dirty() {
                chunk.mark_dirty(true);
            }
            Ok(())
        });
        Ok(())
    }
}
