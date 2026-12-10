use std::sync::Arc;

use pumpkin_macros::{Event, cancellable};
use pumpkin_util::math::vector3::Vector3;

use crate::world::World;

/// An event that occurs when an entity explodes.
#[cancellable]
#[derive(Event, Clone)]
pub struct EntityExplodeEvent {
    /// The world the explosion happens in.
    pub world: Arc<World>,

    /// The ID of the exploding entity.
    pub entity_id: i32,

    /// The position where the explosion occurred.
    pub position: Vector3<f64>,

    /// The yield rate of blocks destroyed.
    pub yield_rate: f32,
}

impl EntityExplodeEvent {
    #[must_use]
    pub const fn new(
        world: Arc<World>,
        entity_id: i32,
        position: Vector3<f64>,
        yield_rate: f32,
    ) -> Self {
        Self {
            world,
            entity_id,
            position,
            yield_rate,
            cancelled: false,
        }
    }
}
