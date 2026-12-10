//! `blend_alpha`, `blend_offset` and `blend_density`, vanilla's hooks for blending
//! new terrain into old chunks.

use std::sync::Arc;

use pumpkin_util::math::vector3::Vector3;

use super::math::Constant;
use super::{NoiseFunctionComponentRange, PassThrough};
use crate::generation::blender::Blender;
use crate::generation::noise::router::chunk_density_function::ChunkSpecificNoiseFunctionComponent;
use crate::generation::noise::router::chunk_noise_router::{
    ChunkNoiseFunctionComponent, MutableChunkNoiseFunctionComponentImpl,
};
use crate::generation::noise::router::density_volume::DensityVolume;
use crate::generation::noise::router::proto_noise_router::IndependentProtoNoiseFunctionComponent;

static ALPHA_WITHOUT_OLD_CHUNKS: IndependentProtoNoiseFunctionComponent =
    IndependentProtoNoiseFunctionComponent::Constant(Constant::new(1.0));
static OFFSET_WITHOUT_OLD_CHUNKS: IndependentProtoNoiseFunctionComponent =
    IndependentProtoNoiseFunctionComponent::Constant(Constant::new(0.0));

/// Largest magnitude reported for `blend_offset`.
const OFFSET_BOUND: f32 = 1.0e6;

#[derive(Clone, Copy, Debug)]
pub enum BlendKind {
    Alpha,
    Offset,
    Density { input_index: usize },
}

#[derive(Clone, Copy, Debug)]
pub struct BlendFunction {
    pub kind: BlendKind,
    min_value: f32,
    max_value: f32,
}

impl BlendFunction {
    #[must_use]
    pub const fn alpha() -> Self {
        Self {
            kind: BlendKind::Alpha,
            min_value: 0.0,
            max_value: 1.0,
        }
    }

    #[must_use]
    pub const fn offset() -> Self {
        Self {
            kind: BlendKind::Offset,
            min_value: -OFFSET_BOUND,
            max_value: OFFSET_BOUND,
        }
    }

    #[must_use]
    pub const fn density(input_index: usize, min_value: f32, max_value: f32) -> Self {
        Self {
            kind: BlendKind::Density { input_index },
            min_value,
            max_value,
        }
    }
}

impl NoiseFunctionComponentRange for BlendFunction {
    #[inline]
    fn min(&self) -> f32 {
        self.min_value
    }

    #[inline]
    fn max(&self) -> f32 {
        self.max_value
    }
}

impl BlendFunction {
    /// The component to evaluate for a chunk: bound to `blender`, or vanilla's empty
    /// blender when no old chunk is near.
    #[must_use]
    pub fn bind<'a>(&self, blender: Option<&Arc<Blender>>) -> ChunkNoiseFunctionComponent<'a> {
        if let Some(blender) = blender {
            return ChunkNoiseFunctionComponent::Chunk(ChunkSpecificNoiseFunctionComponent::Blend(
                BlendSampler::new(*self, Arc::clone(blender)),
            ));
        }
        match self.kind {
            BlendKind::Alpha => ChunkNoiseFunctionComponent::Independent(&ALPHA_WITHOUT_OLD_CHUNKS),
            BlendKind::Offset => {
                ChunkNoiseFunctionComponent::Independent(&OFFSET_WITHOUT_OLD_CHUNKS)
            }
            BlendKind::Density { input_index } => ChunkNoiseFunctionComponent::PassThrough(
                PassThrough::new(input_index, self.min_value, self.max_value),
            ),
        }
    }
}

/// A blend function bound to the old chunks around the chunk being generated.
pub struct BlendSampler {
    function: BlendFunction,
    blender: Arc<Blender>,
}

impl BlendSampler {
    #[must_use]
    pub const fn new(function: BlendFunction, blender: Arc<Blender>) -> Self {
        Self { function, blender }
    }
}

impl NoiseFunctionComponentRange for BlendSampler {
    #[inline]
    fn min(&self) -> f32 {
        self.function.min()
    }

    #[inline]
    fn max(&self) -> f32 {
        self.function.max()
    }
}

impl MutableChunkNoiseFunctionComponentImpl for BlendSampler {
    fn sample(
        &mut self,
        component_stack: &mut [ChunkNoiseFunctionComponent],
        pos: &Vector3<i32>,
    ) -> f32 {
        match self.function.kind {
            BlendKind::Alpha => self.blender.blend_offset_and_factor(pos.x, pos.z).alpha,
            BlendKind::Offset => {
                self.blender
                    .blend_offset_and_factor(pos.x, pos.z)
                    .blending_offset
            }
            BlendKind::Density { input_index } => {
                let noise = ChunkNoiseFunctionComponent::sample_from_stack(
                    &mut component_stack[..=input_index],
                    pos,
                );
                self.blender.blend_density(pos.x, pos.y, pos.z, noise)
            }
        }
    }

    fn sample_volume(
        &mut self,
        component_stack: &mut [ChunkNoiseFunctionComponent],
        buffer: &mut [f32],
        volume: &DensityVolume,
    ) {
        let BlendKind::Density { input_index } = self.function.kind else {
            volume.fill_with(buffer, |pos| self.sample(component_stack, pos));
            return;
        };
        ChunkNoiseFunctionComponent::sample_volume_from_stack(
            &mut component_stack[..=input_index],
            buffer,
            volume,
        );
        let input = buffer.to_vec();
        let mut values = input.into_iter();
        volume.fill_with(buffer, |pos| {
            let noise = values.next().unwrap_or_default();
            self.blender.blend_density(pos.x, pos.y, pos.z, noise)
        });
    }
}
