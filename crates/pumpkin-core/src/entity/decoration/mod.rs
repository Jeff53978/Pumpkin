pub mod armor_stand;
pub mod cushion;
pub mod display;
pub mod end_crystal;
pub mod item_frame;
pub mod leash_knot;
pub mod mannequin;
pub mod painting;

fn attachment_ignores_explosion(
    explosion: &crate::world::Explosion<'_>,
    world: &crate::world::World,
) -> bool {
    explosion
        .source()
        .is_some_and(|source| source.get_entity().is_in_water())
        || !explosion.should_affect_blocklike_entities(world)
}

use super::EntityBase;
use crate::block::blocks::redstone::is_diode;
use crate::world::World;
use crate::world::game_event::GameEventContext;
use item_frame::ItemFrameEntity;
use painting::PaintingEntity;
use pumpkin_data::entity::EntityType;
use pumpkin_data::game_event::GameEvent;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};

pub(crate) struct LastDamage {
    pub(crate) cause: Option<Arc<dyn EntityBase>>,
    pub(crate) time: i64,
}

fn mob_damage_blocked(entity: &super::Entity, cause: Option<&dyn EntityBase>) -> bool {
    cause.is_some_and(|entity| entity.get_mob().is_some())
        && !entity
            .world
            .load()
            .level_info
            .load()
            .game_rules
            .mob_griefing
}

fn kill_with_damage(
    source: &dyn EntityBase,
    damage: &OnceLock<LastDamage>,
    cause: Option<&dyn EntityBase>,
) -> bool {
    let entity = source.get_entity();
    let world = entity.world.load_full();
    let context = GameEventContext::new(Some(source), None);
    // The victim is already the event source. A strong self-reference would keep it alive.
    let cause = cause.filter(|other| !std::ptr::eq(other.get_entity(), entity));
    let cause = GameEventContext::new(cause, None).captured_source;
    if entity.is_removed()
        || damage
            .set(LastDamage {
                cause,
                time: world.get_world_age(),
            })
            .is_err()
    {
        return false;
    }
    if !world.discard_entity(source) {
        return false;
    }
    world.emit_game_event_with_context(GameEvent::EntityDie.name(), entity.pos.load(), &context);
    true
}

use pumpkin_data::BlockDirection;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

/// Vanilla `HangingEntity`: half a pixel short of the block's center, against the wall.
const SHIFT_TO_BLOCK_WALL: f64 = 0.46875;

/// The offset of a hanging entity's position from the center of the block it hangs in
/// (vanilla `calculateBoundingBox`). A painting with an even width or height is shifted
/// half a block to its left or up; an item frame is one block in size.
fn hanging_offset(facing: BlockDirection, width: u32, height: u32) -> Vector3<f64> {
    let wall = facing.to_offset().to_f64() * -SHIFT_TO_BLOCK_WALL;
    let horizontal = if width.is_multiple_of(2) { 0.5 } else { 0.0 };
    let vertical = if height.is_multiple_of(2) { 0.5 } else { 0.0 };
    let left = if horizontal == 0.0 {
        Vector3::new(0.0, 0.0, 0.0)
    } else {
        facing.rotate_counter_clockwise().to_offset().to_f64() * horizontal
    };
    wall + left + Vector3::new(0.0, vertical, 0.0)
}

/// The position of a hanging entity that hangs in `block`, facing `facing`.
#[must_use]
pub fn hanging_position(
    block: BlockPos,
    facing: BlockDirection,
    width: u32,
    height: u32,
) -> Vector3<f64> {
    block.0.to_f64() + Vector3::new(0.5, 0.5, 0.5) + hanging_offset(facing, width, height)
}

/// The block a hanging entity at `position` hangs in (vanilla `HangingEntity.pos`), the
/// inverse of [`hanging_position`].
#[must_use]
pub fn hanging_block(
    position: Vector3<f64>,
    facing: BlockDirection,
    width: u32,
    height: u32,
) -> BlockPos {
    BlockPos::floored_v(position - hanging_offset(facing, width, height))
}

/// Vanilla `BlockAttachedEntity.tick`: the ticks between two checks of the support.
const SURVIVAL_CHECK_INTERVAL: u8 = 100;

/// The width and height of an item frame without a map.
const ITEM_FRAME_SIZE: f64 = 0.75;

/// Half the diagonal of the largest painting, rounded up.
const MAX_HANGING_REACH: f64 = 3.0;

/// Counts a tick and tells whether the entity has to check that it still hangs.
fn is_survival_check_due(ticks_since_check: &AtomicU8) -> bool {
    let ticks = ticks_since_check.load(Ordering::Relaxed);
    let due = ticks >= SURVIVAL_CHECK_INTERVAL;
    ticks_since_check.store(if due { 0 } else { ticks + 1 }, Ordering::Relaxed);
    due
}

/// Vanilla `calculateBoundingBox` of a hanging entity whose position is `center`.
fn hanging_box(
    center: Vector3<f64>,
    facing: BlockDirection,
    width: f64,
    height: f64,
) -> BoundingBox {
    const DEPTH: f64 = 0.0625;
    let normal = facing.to_offset();
    BoundingBox::of_size(
        center,
        if normal.x == 0 { width } else { DEPTH },
        if normal.y == 0 { height } else { DEPTH },
        if normal.z == 0 { width } else { DEPTH },
    )
}

/// The facing and box of a hanging entity, `None` for every other entity.
fn hanging_bounds(entity: &dyn EntityBase) -> Option<(BlockDirection, BoundingBox)> {
    let pos = entity.get_entity().pos.load();
    if let Some(frame) = entity.cast_any().downcast_ref::<ItemFrameEntity>() {
        let facing = frame.get_facing();
        return Some((
            facing,
            hanging_box(pos, facing, ITEM_FRAME_SIZE, ITEM_FRAME_SIZE),
        ));
    }
    let painting = entity.cast_any().downcast_ref::<PaintingEntity>()?;
    let variant = painting.variant();
    let facing = painting.facing();
    Some((
        facing,
        hanging_box(
            pos,
            facing,
            f64::from(variant.width()),
            f64::from(variant.height()),
        ),
    ))
}

/// Vanilla `HangingEntity.canCoexist`. `id` is the entity itself once it is in the world.
fn can_coexist(
    world: &World,
    id: Option<i32>,
    entity_type: &EntityType,
    facing: BlockDirection,
    pop_box: &BoundingBox,
    allow_intersecting_same_type: bool,
) -> bool {
    world
        .get_entities_at_box(&pop_box.expand_all(MAX_HANGING_REACH))
        .iter()
        .filter(|other| Some(other.get_entity().entity_id) != id)
        .all(|other| {
            let Some((other_facing, other_box)) = hanging_bounds(other.as_ref()) else {
                return true;
            };
            let same_type = other.get_entity().entity_type == entity_type;
            !other_box.intersects(pop_box)
                || !(other_facing == facing || same_type && !allow_intersecting_same_type)
        })
}

fn is_supporting_block(world: &World, pos: &BlockPos, allow_diode: bool) -> bool {
    let (block, state) = world.get_block_and_state(pos);
    state.is_solid() || allow_diode && is_diode(block)
}

/// Vanilla `ItemFrame.survives` for a frame in `block`.
#[must_use]
pub fn item_frame_survives(
    world: &World,
    id: Option<i32>,
    entity_type: &EntityType,
    block: BlockPos,
    facing: BlockDirection,
) -> bool {
    let pop_box = hanging_box(
        hanging_position(block, facing, 1, 1),
        facing,
        ITEM_FRAME_SIZE,
        ITEM_FRAME_SIZE,
    );
    let support = block.offset(facing.opposite().to_offset());
    world.no_block_collision(pop_box)
        && is_supporting_block(world, &support, facing.is_horizontal())
        && can_coexist(world, id, entity_type, facing, &pop_box, true)
}

#[cfg(test)]
mod tests {
    use super::{hanging_block, hanging_position};
    use pumpkin_data::BlockDirection;
    use pumpkin_util::math::position::BlockPos;
    use pumpkin_util::math::vector3::Vector3;

    #[test]
    fn hanging_block_inverts_hanging_position() {
        let block = BlockPos(Vector3::new(10, 64, -20));
        for facing in [
            BlockDirection::North,
            BlockDirection::South,
            BlockDirection::West,
            BlockDirection::East,
        ] {
            for width in 1..=4 {
                for height in 1..=4 {
                    let position = hanging_position(block, facing, width, height);
                    assert_eq!(
                        hanging_block(position, facing, width, height),
                        block,
                        "{facing:?} {width}x{height}"
                    );
                }
            }
        }
        for facing in [BlockDirection::Up, BlockDirection::Down] {
            let position = hanging_position(block, facing, 1, 1);
            assert_eq!(hanging_block(position, facing, 1, 1), block);
        }
    }

    /// Vanilla: a 2x2 painting facing north sits half a block left and up of its block.
    #[test]
    fn even_sized_painting_sits_off_its_block_center() {
        let block = BlockPos(Vector3::new(10, 64, 19));
        let position = hanging_position(block, BlockDirection::North, 2, 2);
        assert_eq!(position.x, 10.0);
        assert_eq!(position.y, 65.0);
        assert!((position.z - 19.96875).abs() < 1e-9);
        // The client's `BlockPos.containing` of that position would be a different block,
        // which is why the block itself is sent.
        assert_ne!(BlockPos::floored_v(position), block);
    }
}
