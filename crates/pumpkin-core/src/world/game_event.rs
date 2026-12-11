use pumpkin_data::BlockDirection;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_util::math::{
    boundingbox::BoundingBox,
    position::{BlockPos, chunk_section_from_pos},
    vector2::Vector2,
    vector3::Vector3,
};
use pumpkin_world::generation::section_coords::section_to_block;

use super::{World, entity_islands};
use crate::block::blocks::redstone::sculk_sensor::SculkSensorBlock;
use crate::block::entities::calibrated_sculk_sensor::CalibratedSculkSensorBlockEntity;
use crate::block::entities::sculk_sensor::SculkSensorBlockEntity;
use crate::entity::EntityBase;

pub struct GameEventContext<'a> {
    pub source_entity: Option<&'a dyn EntityBase>,
}

pub trait GameEventListener {
    fn listener_position(&self) -> Vector3<f64>;

    fn listener_radius(&self) -> i32;

    fn handle_game_event(
        &self,
        world: &World,
        event: GameEvent,
        context: &GameEventContext<'_>,
        source_position: Vector3<f64>,
    ) -> bool;
}

fn notified_sections(center: BlockPos, radius: i32) -> (Vector3<i32>, Vector3<i32>) {
    (
        chunk_section_from_pos(&center.offset(Vector3::new(-radius, -radius, -radius))),
        chunk_section_from_pos(&center.offset(Vector3::new(radius, radius, radius))),
    )
}

/// The chunk sections whose listeners an event at `position` can notify.
#[must_use]
pub fn notified_area(position: Vector3<f64>, radius: i32) -> BoundingBox {
    let (section_min, section_max) = notified_sections(BlockPos::floored_v(position), radius);
    let block_min = |section: i32| f64::from(section_to_block(section));
    BoundingBox::new(
        Vector3::new(
            block_min(section_min.x),
            block_min(section_min.y),
            block_min(section_min.z),
        ),
        Vector3::new(
            block_min(section_max.x + 1),
            block_min(section_max.y + 1),
            block_min(section_max.z + 1),
        ),
    )
}

/// Vanilla `isValidVibration`'s rules for the entity that caused the event.
pub(crate) fn entity_may_vibrate(event: GameEvent, context: &GameEventContext<'_>) -> bool {
    let Some(source) = context.source_entity else {
        return true;
    };
    let ignored_while_sneaking = tag::GameEvent::MINECRAFT_IGNORE_VIBRATIONS_SNEAKING
        .0
        .contains(&event.name());
    !source.is_spectator()
        && (!source.is_stepping_carefully() || !ignored_while_sneaking)
        && !source.dampens_vibrations()
}

/// Whether `event` is a vibration a sculk sensor can hear.
pub(crate) fn vibration_allowed(event: GameEvent, context: &GameEventContext<'_>) -> bool {
    tag::GameEvent::MINECRAFT_VIBRATIONS
        .0
        .contains(&event.name())
        && entity_may_vibrate(event, context)
}

/// Vanilla `VibrationSystem.Listener.isOccluded`: wool between the two blocks silences it.
pub(crate) fn is_occluded(world: &World, origin: Vector3<f64>, destination: Vector3<f64>) -> bool {
    let from = BlockPos::floored_v(origin).to_centered_f64();
    let to = BlockPos::floored_v(destination).to_centered_f64();
    BlockDirection::all().iter().all(|direction| {
        let nudged_source = from + direction.to_offset().to_f64() * f64::from(1.0e-5f32);
        pumpkin_world::clip::traverse_blocks(nudged_source, to, |pos| {
            world
                .get_block(pos)
                .has_tag(&tag::Block::MINECRAFT_OCCLUDES_VIBRATION_SIGNALS)
                .then_some(())
        })
        .is_some()
    })
}

impl World {
    /// Vanilla gives every sensor in range its own listener.
    fn post_game_event_to_sensors(
        &self,
        event: GameEvent,
        position: Vector3<f64>,
        context: &GameEventContext<'_>,
    ) {
        if !vibration_allowed(event, context) {
            return;
        }
        let center = BlockPos::floored_v(position);
        let mut sensors = Vec::new();
        for chunk_x in (center.0.x - 16) >> 4..=(center.0.x + 16) >> 4 {
            for chunk_z in (center.0.z - 16) >> 4..=(center.0.z + 16) >> 4 {
                // Never blocks: the event may come from code that holds this map.
                if let dashmap::try_result::TryResult::Present(entities) =
                    self.block_entities.try_get(&Vector2::new(chunk_x, chunk_z))
                {
                    sensors.extend(entities.iter().filter_map(|(pos, entity)| {
                        let id = entity.resource_location();
                        (id == SculkSensorBlockEntity::ID
                            || id == CalibratedSculkSensorBlockEntity::ID)
                            .then_some(*pos)
                    }));
                }
            }
        }
        for pos in sensors {
            SculkSensorBlock::hear(self, &pos, event, context, position);
        }
    }

    pub(super) fn post_game_event(
        &self,
        event: GameEvent,
        position: Vector3<f64>,
        context: &GameEventContext<'_>,
    ) {
        self.post_game_event_to_sensors(event, position, context);
        let radius = event.notification_radius();
        let center = BlockPos::floored_v(position);
        let (section_min, section_max) = notified_sections(center, radius);
        let area = notified_area(position, radius);
        for entity in self.entity_index.listeners(self.entities.load_full(), area) {
            let Some(mob) = entity.get_mob() else {
                continue;
            };
            if !self
                .level
                .is_chunk_loaded(&entity.get_entity().chunk_pos.load())
            {
                continue;
            }
            mob.for_each_game_event_listener(&mut |listener| {
                let listener_block = BlockPos::floored_v(listener.listener_position());
                let section = chunk_section_from_pos(&listener_block);
                let listener_radius = listener.listener_radius();
                if section.x < section_min.x
                    || section.y < section_min.y
                    || section.z < section_min.z
                    || section.x > section_max.x
                    || section.y > section_max.y
                    || section.z > section_max.z
                    || listener_block.squared_distance(&center) > listener_radius * listener_radius
                {
                    return;
                }
                entity_islands::check_reached(entity.get_entity().entity_id);
                listener.handle_game_event(self, event, context, position);
            });
        }
    }
}
