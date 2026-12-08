use std::sync::Arc;

use pumpkin_data::{
    Block, BlockDirection, BlockState, BlockStateId,
    block_properties::{HorizontalFacing, RailShape, RailShapeStraight},
};
use pumpkin_util::math::{boundingbox::BoundingBox, position::BlockPos};
use pumpkin_world::world::{BlockAccessor, BlockFlags};

use crate::block::entities::piston::PistonBlockEntity;
use crate::world::World;

use super::{HorizontalFacingRailExt, Rail, RailElevation, RailProperties, StraightRailShapeExt};

pub(super) fn rail_placement_is_valid(world: &World, block: &Block, pos: &BlockPos) -> bool {
    if !can_support_rigid_block(world, &pos.down()) {
        return false;
    }

    let state_id = world.get_block_state_id(pos);
    let rail_props = RailProperties::new(state_id, block);
    let rail_leaning_direction = match rail_props.shape() {
        RailShape::AscendingNorth => Some(HorizontalFacing::North),
        RailShape::AscendingSouth => Some(HorizontalFacing::South),
        RailShape::AscendingEast => Some(HorizontalFacing::East),
        RailShape::AscendingWest => Some(HorizontalFacing::West),
        _ => None,
    };

    if let Some(direction) = rail_leaning_direction
        && !can_support_rigid_block(world, &pos.offset(direction.to_offset()))
    {
        return false;
    }

    true
}

/// Vanilla `canSupportRigidBlock`. A block still being moved by a piston counts with the shape
/// of the block it carries, because vanilla gives `moving_piston` that shape through its block
/// entity: rails pushed up together with their support stay in place.
fn can_support_rigid_block(world: &World, pos: &BlockPos) -> bool {
    if world.get_block(pos) == &Block::MOVING_PISTON {
        return world.get_block_entity(pos).is_some_and(|entity| {
            entity
                .as_any()
                .downcast_ref::<PistonBlockEntity>()
                .and_then(PistonBlockEntity::finished_block_state)
                .is_some_and(is_up_face_rigid)
        });
    }
    is_up_face_rigid(world.get_block_state(pos))
}

pub(super) fn can_place_rail_at(world: &dyn BlockAccessor, pos: &BlockPos) -> bool {
    is_up_face_rigid(world.get_block_state(&pos.down()))
}

/// Vanilla `isFaceSturdy(level, pos, Direction.UP, SupportType.RIGID)`: the top face only has to
/// cover the outer two-pixel ring, so hoppers, cauldrons and composters hold rails too.
fn is_up_face_rigid(state: &BlockState) -> bool {
    if state.is_side_solid(BlockDirection::Up) {
        return true;
    }
    let top_faces: Vec<BoundingBox> = state
        .get_block_collision_shapes()
        .filter(|shape| shape.max.y >= 1.0 - 1.0e-7)
        .collect();
    if top_faces.is_empty() {
        return false;
    }
    (0..16).all(|x| {
        (0..16).all(|z| {
            let in_ring = !(2..14).contains(&x) || !(2..14).contains(&z);
            if !in_ring {
                return true;
            }
            let (cx, cz) = ((f64::from(x) + 0.5) / 16.0, (f64::from(z) + 0.5) / 16.0);
            top_faces.iter().any(|shape| {
                shape.min.x <= cx && cx <= shape.max.x && shape.min.z <= cz && cz <= shape.max.z
            })
        })
    })
}

pub(super) fn compute_placed_rail_shape(
    world: &World,
    block_pos: &BlockPos,
    default_shape: RailShapeStraight,
) -> RailShapeStraight {
    let north = Rail::find_if_unlocked(world, block_pos, HorizontalFacing::North);
    let south = Rail::find_if_unlocked(world, block_pos, HorizontalFacing::South);
    let west = Rail::find_if_unlocked(world, block_pos, HorizontalFacing::West);
    let east = Rail::find_if_unlocked(world, block_pos, HorizontalFacing::East);

    let has_north_or_south = north.is_some() || south.is_some();
    let has_east_or_west = west.is_some() || east.is_some();

    let mut shape = if has_north_or_south && !has_east_or_west {
        RailShapeStraight::NorthSouth
    } else if has_east_or_west && !has_north_or_south {
        RailShapeStraight::EastWest
    } else {
        default_shape
    };

    if shape == RailShapeStraight::NorthSouth {
        if north.is_some_and(|r| r.elevation == RailElevation::Up) {
            shape = RailShapeStraight::AscendingNorth;
        }
        if south.is_some_and(|r| r.elevation == RailElevation::Up) {
            shape = RailShapeStraight::AscendingSouth;
        }
    } else if shape == RailShapeStraight::EastWest {
        if east.is_some_and(|r| r.elevation == RailElevation::Up) {
            shape = RailShapeStraight::AscendingEast;
        }
        if west.is_some_and(|r| r.elevation == RailElevation::Up) {
            shape = RailShapeStraight::AscendingWest;
        }
    }

    shape
}

/// Vanilla `BaseRailBlock.onPlace`: a straight rail set by a command or a piston connects to
/// its neighbours too, keeping its own shape when that is ambiguous.
pub(super) fn update_placed_straight_rail(
    world: &Arc<World>,
    block: &Block,
    state_id: BlockStateId,
    old_state_id: BlockStateId,
    block_pos: &BlockPos,
) -> BlockStateId {
    if Block::from_state_id(old_state_id) == block {
        return state_id;
    }
    let RailProperties::StraightRail(mut props) = RailProperties::new(state_id, block) else {
        return state_id;
    };
    let shape = compute_placed_rail_shape(world, block_pos, props.shape);
    if shape == props.shape {
        return state_id;
    }
    props.shape = shape;
    let new_state_id = props.to_state_id(block);
    world.set_block_state(block_pos, new_state_id, BlockFlags::NOTIFY_ALL);
    new_state_id
}

pub(super) fn update_flanking_rails_shape(
    world: &Arc<World>,
    block: &Block,
    state_id: BlockStateId,
    block_pos: &BlockPos,
) {
    for direction in RailProperties::new(state_id, block).directions() {
        let Some(mut flanking_rail) =
            Rail::find_with_elevation(world, block_pos.offset(direction.to_offset()))
        else {
            // Skip non-rail blocks
            continue;
        };

        let new_shape =
            compute_flanking_rail_new_shape(world, &flanking_rail, direction.opposite());

        if new_shape != flanking_rail.properties.shape() {
            flanking_rail.properties.set_shape(new_shape);
            world.set_block_state(
                &flanking_rail.position,
                flanking_rail.properties.to_state_id(flanking_rail.block),
                BlockFlags::NOTIFY_ALL,
            );
        }
    }
}

fn compute_flanking_rail_new_shape(
    world: &World,
    rail: &Rail,
    flanking_from: HorizontalFacing,
) -> RailShape {
    let mut connected_towards = Vec::with_capacity(2);
    let mut is_already_connected_to_elevated_rail = false;

    for neighbor_direction in rail.properties.directions() {
        if neighbor_direction == flanking_from {
            // Rails pointing to where the player placed are not connected
            continue;
        }

        let Some(maybe_connected_rail) =
            Rail::find_with_elevation(world, rail.position.offset(neighbor_direction.to_offset()))
        else {
            // Rails pointing to non-rail blocks are not connected
            continue;
        };

        if maybe_connected_rail
            .properties
            .directions()
            .into_iter()
            .any(|d| d == neighbor_direction.opposite())
        {
            // Rails pointing to other rails that are pointing back are connected
            connected_towards.push(neighbor_direction);
            is_already_connected_to_elevated_rail =
                maybe_connected_rail.elevation == RailElevation::Up;
        }
    }

    let new_neighbor_directions = match connected_towards.len() {
        2 => {
            // Do not update rails that are locked (aka fully connected)
            return rail.properties.shape();
        }
        1 => [connected_towards[0], flanking_from],
        0 => [flanking_from, flanking_from.opposite()],
        _ => {
            tracing::error!(
                "Rails only have two sides, but got {}",
                connected_towards.len()
            );
            return rail.properties.shape();
        }
    };

    // Handle rails that want to be straight
    if new_neighbor_directions
        .iter()
        .all(|d| *d == flanking_from || *d == flanking_from.opposite())
    {
        if rail.elevation == RailElevation::Down {
            if is_already_connected_to_elevated_rail {
                // Prioritize the South/West ascending
                return match flanking_from {
                    HorizontalFacing::South | HorizontalFacing::North => RailShape::AscendingSouth,
                    HorizontalFacing::West | HorizontalFacing::East => RailShape::AscendingWest,
                };
            }

            return flanking_from.to_rail_shape_ascending_towards().as_shape();
        } else if is_already_connected_to_elevated_rail {
            return connected_towards[0]
                .to_rail_shape_ascending_towards()
                .as_shape();
        }

        // Reset the shape to flat even if the rail already had good directions
        return rail.get_new_rail_shape(new_neighbor_directions[0], new_neighbor_directions[1]);
    }

    // Handle straight rails that want to curve
    if !rail.properties.can_curve() {
        return if new_neighbor_directions[0] == HorizontalFacing::North
            || new_neighbor_directions[0] == HorizontalFacing::South
        {
            if rail.elevation == RailElevation::Down {
                // The rail is down so it should be ascending
                flanking_from.to_rail_shape_ascending_towards().as_shape()
            } else {
                rail.get_new_rail_shape(new_neighbor_directions[0], new_neighbor_directions[1])
            }
        } else {
            rail.properties.shape()
        };
    }

    rail.get_new_rail_shape(new_neighbor_directions[0], new_neighbor_directions[1])
}
