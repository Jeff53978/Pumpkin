//! Port of vanilla `net.minecraft.world.level.levelgen.blending.Blender`.
//!
//! Newly generated terrain near old chunks is bent towards their surface height,
//! density and biomes, so that there is no cliff where the generators meet.

use std::sync::{Arc, LazyLock};

use pumpkin_data::chunk::Biome;
use pumpkin_data::noise_parameter::DoublePerlinNoiseParameters;
use pumpkin_util::random::xoroshiro128::Xoroshiro;
use rustc_hash::FxHashMap;

use crate::generation::noise::perlin::DoublePerlinNoiseSampler;

pub mod blending_data;
pub mod index;

use blending_data::{BlendingData, NO_VALUE, side};
use index::BlendingIndex;

/// `QuartPos.fromSection(7) - 1`
const HEIGHT_BLENDING_RANGE_CELLS: i32 = (7 << 2) - 1;
/// `QuartPos.toSection(HEIGHT_BLENDING_RANGE_CELLS + 3)`
const HEIGHT_BLENDING_RANGE_CHUNKS: i32 = (HEIGHT_BLENDING_RANGE_CELLS + 3) >> 2;
/// `QuartPos.toSection(5)`
const DENSITY_BLENDING_RANGE_CHUNKS: i32 = 5 >> 2;

static SHIFT_NOISE: LazyLock<DoublePerlinNoiseSampler> = LazyLock::new(|| {
    let mut random = Xoroshiro::from_seed(42);
    DoublePerlinNoiseSampler::from_params(&mut random, &DoublePerlinNoiseParameters::OFFSET, false)
});

fn shift_noise(x: i32, y: i32, z: i32) -> f64 {
    SHIFT_NOISE.sample(f64::from(x), f64::from(y), f64::from(z)) as f64
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlendingOutput {
    pub alpha: f32,
    pub blending_offset: f32,
}

type PlacedData = ((i32, i32), Arc<BlendingData>);

/// The old chunks that influence the generation of one chunk.
#[derive(Debug, Default)]
pub struct Blender {
    /// In position order, so that results do not depend on hash order.
    height_and_biome: Vec<PlacedData>,
    density: Vec<PlacedData>,
    by_position: FxHashMap<(i32, i32), Arc<BlendingData>>,
    /// Old chunks at and next to the centre chunk: block offset from it, vertical
    /// centre and half height. Carvers keep away from these.
    carving_obstacles: Vec<(i32, i32, f64, f64)>,
}

fn distance_to_cube(x: f64, y: f64, z: f64, radius_y: f64) -> f64 {
    let dx = (x.abs() - 8.0).max(0.0);
    let dy = (y.abs() - radius_y).max(0.0);
    let dz = (z.abs() - 8.0).max(0.0);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

impl Blender {
    /// Vanilla `Blender.of`; `None` is vanilla's empty blender.
    #[must_use]
    pub fn of(index: &BlendingIndex, center_x: i32, center_z: i32) -> Option<Self> {
        if index.is_empty() {
            return None;
        }

        let mut blender = Self::default();
        let range = HEIGHT_BLENDING_RANGE_CHUNKS;
        let max_distance_squared = (range + 1) * (range + 1);
        for dx in -range..=range {
            for dz in -range..=range {
                if dx * dx + dz * dz > max_distance_squared {
                    continue;
                }
                let position = (center_x + dx, center_z + dz);
                let Some(data) = index.get(position.0, position.1) else {
                    continue;
                };
                blender.height_and_biome.push((position, Arc::clone(data)));
                blender.by_position.insert(position, Arc::clone(data));
                if dx.abs() <= DENSITY_BLENDING_RANGE_CHUNKS
                    && dz.abs() <= DENSITY_BLENDING_RANGE_CHUNKS
                {
                    blender.density.push((position, Arc::clone(data)));
                }
            }
        }

        let around = std::iter::once((0, 0)).chain(
            side::ALL
                .iter()
                .map(|&(_, step_x, step_z)| (step_x, step_z)),
        );
        for (step_x, step_z) in around {
            if let Some(data) = index.get(center_x + step_x, center_z + step_z) {
                let radius_y = f64::from(data.height()) / 2.0;
                blender.carving_obstacles.push((
                    step_x * 16,
                    step_z * 16,
                    f64::from(data.min_y()) + radius_y,
                    radius_y,
                ));
            }
        }

        (!blender.height_and_biome.is_empty() || !blender.carving_obstacles.is_empty())
            .then_some(blender)
    }

    fn height_to_offset(height: f64) -> f64 {
        let target_y = height + 0.5;
        let target_y_mod = target_y.rem_euclid(8.0);
        (32.0 * (target_y - 128.0) - 3.0 * (target_y - 120.0) * target_y_mod
            + 3.0 * target_y_mod * target_y_mod)
            / (128.0 * (32.0 - 3.0 * target_y_mod))
    }

    /// Value stored by the old chunk that owns this quart column, if any.
    fn fixed_value(
        &self,
        cell_x: i32,
        cell_z: i32,
        get: impl Fn(&BlendingData, i32, i32) -> f32,
    ) -> f32 {
        let chunk_x = cell_x >> 2;
        let chunk_z = cell_z >> 2;
        let min_x = cell_x.trailing_zeros() >= 2;
        let min_z = cell_z.trailing_zeros() >= 2;
        let read = |chunk_x: i32, chunk_z: i32| {
            self.by_position
                .get(&(chunk_x, chunk_z))
                .map_or(NO_VALUE, |data| {
                    get(data, cell_x - (chunk_x << 2), cell_z - (chunk_z << 2))
                })
        };

        let mut value = read(chunk_x, chunk_z);
        if value == NO_VALUE {
            if min_x && min_z {
                value = read(chunk_x - 1, chunk_z - 1);
            }
            if value == NO_VALUE {
                if min_x {
                    value = read(chunk_x - 1, chunk_z);
                }
                if value == NO_VALUE && min_z {
                    value = read(chunk_x, chunk_z - 1);
                }
            }
        }
        value
    }

    /// Vanilla `blendOffsetAndFactor`.
    #[must_use]
    pub fn blend_offset_and_factor(&self, block_x: i32, block_z: i32) -> BlendingOutput {
        let cell_x = block_x >> 2;
        let cell_z = block_z >> 2;
        let fixed = self.fixed_value(cell_x, cell_z, BlendingData::height_at);
        if fixed != NO_VALUE {
            return BlendingOutput {
                alpha: 0.0,
                blending_offset: Self::height_to_offset(f64::from(fixed)) as f32,
            };
        }

        let mut total_weight = 0.0f64;
        let mut weighted_heights = 0.0f64;
        let mut closest = f64::INFINITY;
        for &((chunk_x, chunk_z), ref data) in &self.height_and_biome {
            data.for_each_height(chunk_x << 2, chunk_z << 2, |x, z, height| {
                let distance = f64::from(cell_x - x).hypot(f64::from(cell_z - z));
                if distance <= f64::from(HEIGHT_BLENDING_RANGE_CELLS) {
                    closest = closest.min(distance);
                    let weight = 1.0 / (distance * distance * distance * distance);
                    weighted_heights += f64::from(height) * weight;
                    total_weight += weight;
                }
            });
        }

        if closest == f64::INFINITY {
            return BlendingOutput {
                alpha: 1.0,
                blending_offset: 0.0,
            };
        }
        let average = weighted_heights / total_weight;
        let alpha = (closest / f64::from(HEIGHT_BLENDING_RANGE_CELLS + 1)).clamp(0.0, 1.0);
        let alpha = 3.0 * alpha * alpha - 2.0 * alpha * alpha * alpha;
        BlendingOutput {
            alpha: alpha as f32,
            blending_offset: Self::height_to_offset(average) as f32,
        }
    }

    /// Vanilla `blendDensity`.
    #[must_use]
    pub fn blend_density(&self, block_x: i32, block_y: i32, block_z: i32, noise: f32) -> f32 {
        let cell_x = block_x >> 2;
        // Truncating division, as in vanilla.
        let cell_y = block_y / 8;
        let cell_z = block_z >> 2;
        let fixed = self.fixed_value(cell_x, cell_z, |data, x, z| data.density_at(x, cell_y, z));
        if fixed != NO_VALUE {
            return fixed;
        }

        let mut total_weight = 0.0f64;
        let mut weighted_densities = 0.0f64;
        let mut closest = f64::INFINITY;
        for &((chunk_x, chunk_z), ref data) in &self.density {
            data.for_each_density(
                chunk_x << 2,
                chunk_z << 2,
                cell_y - 1,
                cell_y + 1,
                |x, y, z, density| {
                    let dx = f64::from(cell_x - x);
                    let dy = f64::from((cell_y - y) * 2);
                    let dz = f64::from(cell_z - z);
                    let distance = (dx * dx + dy * dy + dz * dz).sqrt();
                    if distance <= 2.0 {
                        closest = closest.min(distance);
                        let weight = 1.0 / (distance * distance * distance * distance);
                        weighted_densities += f64::from(density) * weight;
                        total_weight += weight;
                    }
                },
            );
        }

        if closest == f64::INFINITY {
            return noise;
        }
        let average = weighted_densities / total_weight;
        let alpha = (closest / 3.0).clamp(0.0, 1.0);
        (average + alpha * (f64::from(noise) - average)) as f32
    }

    /// Vanilla `blendBiome`; `None` keeps the generator's own biome.
    #[must_use]
    #[expect(
        clippy::imprecise_flops,
        reason = "vanilla's Mth.length is a plain sqrt"
    )]
    pub fn blend_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> Option<&'static Biome> {
        let mut closest = f32::INFINITY;
        let mut closest_biome = None;
        for &((chunk_x, chunk_z), ref data) in &self.height_and_biome {
            data.for_each_biome(chunk_x << 2, quart_y, chunk_z << 2, |x, z, biome| {
                let dx = (quart_x - x) as f32;
                let dz = (quart_z - z) as f32;
                let distance = (dx * dx + dz * dz).sqrt();
                if distance <= HEIGHT_BLENDING_RANGE_CELLS as f32 && distance < closest {
                    closest = distance;
                    closest_biome = Some(biome);
                }
            });
        }

        let biome = closest_biome?;
        let shift = shift_noise(quart_x, 0, quart_z) as f32 * 12.0;
        let alpha = ((closest + shift) / (HEIGHT_BLENDING_RANGE_CELLS + 1) as f32).clamp(0.0, 1.0);
        if alpha > 0.5 {
            None
        } else {
            Biome::from_id(biome)
        }
    }

    /// Whether carvers must leave this block alone.
    ///
    /// `x` and `z` are relative to the centre chunk, `y` is absolute. Vanilla 26.3
    /// passes this filter to `applyCarvingMask`: in a chunk at or next to an old chunk
    /// only blocks within four blocks of old terrain are carved.
    #[must_use]
    pub fn blocks_carving(&self, x: i32, y: i32, z: i32) -> bool {
        if self.carving_obstacles.is_empty() {
            return false;
        }
        let shifted_x = f64::from(x) + 0.5 + shift_noise(x, y, z) * 4.0;
        let shifted_y = f64::from(y) + 0.5 + shift_noise(y, z, x) * 4.0;
        let shifted_z = f64::from(z) + 0.5 + shift_noise(z, x, y) * 4.0;
        !self
            .carving_obstacles
            .iter()
            .any(|&(offset_x, offset_z, center_y, radius_y)| {
                distance_to_cube(
                    shifted_x - 8.0 - f64::from(offset_x),
                    shifted_y - center_y,
                    shifted_z - 8.0 - f64::from(offset_z),
                    radius_y,
                ) < 4.0
            })
    }
}
