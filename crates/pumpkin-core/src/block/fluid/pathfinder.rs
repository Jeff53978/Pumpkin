use super::physics;
use crate::block::fluid::flowing_trait::{FlowingFluid, HORIZONTAL};
use crate::world::World;
use pumpkin_data::{
    BlockDirection, BlockState,
    fluid::{FlowingFluidProperties, Fluid},
};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// Index in vanilla's `EnumMap<Direction, _>`, which is also the order fluid spreads in.
const fn spread_slot(direction: BlockDirection) -> usize {
    match direction {
        BlockDirection::North => 0,
        BlockDirection::South => 1,
        BlockDirection::West => 2,
        _ => 3,
    }
}

/// Vanilla `SpreadContext.isHole`.
fn is_hole<T: FlowingFluid + ?Sized>(
    fluid_impl: &T,
    world: &Arc<World>,
    fluid: &'static Fluid,
    pos: &BlockPos,
    state: &BlockState,
) -> bool {
    let below_pos = pos.down();
    let below = world.get_block_state(&below_pos);
    fluid_impl.is_water_hole(fluid, pos, state, &below_pos, below)
}

/// Vanilla `canPassThrough` with the flowing fluid: no source of this fluid, room for a
/// flowing fluid and no wall in between.
fn can_pass_through<T: FlowingFluid + ?Sized>(
    fluid_impl: &T,
    fluid: &'static Fluid,
    pos: &BlockPos,
    state: &BlockState,
    direction: BlockDirection,
    target_pos: &BlockPos,
    target: &BlockState,
) -> bool {
    fluid_impl.can_maybe_pass_through(fluid, pos, state, direction, target_pos, target)
        && physics::can_hold_specific_fluid(target, false)
}

/// Vanilla `getSpread`: the sides with the shortest way down, and the fluid each one gets.
/// `None` as fluid means the side is emptied, like vanilla's `Fluids.EMPTY`.
pub fn get_spread<T: FlowingFluid + Sync + ?Sized>(
    fluid_impl: &T,
    world: &Arc<World>,
    fluid: &'static Fluid,
    pos: &BlockPos,
    state: &BlockState,
) -> [Option<(BlockDirection, Option<FlowingFluidProperties>)>; 4] {
    let mut lowest = 1000;
    let mut result = [None; 4];

    for direction in HORIZONTAL {
        let side_pos = pos.offset(direction.to_offset());
        let side = world.get_block_state(&side_pos);
        if !fluid_impl.can_maybe_pass_through(fluid, pos, state, direction, &side_pos, side) {
            continue;
        }
        let new = fluid_impl.get_new_liquid(world, fluid, &side_pos);
        if !physics::can_hold_specific_fluid(side, fluid_impl.is_water_source(fluid, new)) {
            continue;
        }

        let distance = if is_hole(fluid_impl, world, fluid, &side_pos, side) {
            0
        } else {
            slope_distance(fluid_impl, world, fluid, side_pos, direction.opposite())
        };

        if distance < lowest {
            result = [None; 4];
        }
        if distance <= lowest {
            if fluid_impl.can_be_replaced_with(
                world,
                fluid,
                &side_pos,
                side,
                new.is_some(),
                direction,
            ) {
                result[spread_slot(direction)] = Some((direction, new));
            }
            lowest = distance;
        }
    }
    result
}

/// Largest pass value checked by vanilla's recursive slope search.
const MAX_REACH: i32 = Fluid::MAX_SLOPE_FIND_DISTANCE as i32;
/// Grid around the start holding every node within reach.
const GRID: i32 = 2 * MAX_REACH + 1;
const CELLS: usize = (GRID * GRID) as usize;

/// Vanilla `getSlopeDistance`: steps to the nearest hole, 1000 if there is none in reach.
///
/// Vanilla searches depth first; a breadth first search finds the same shortest distance.
/// Each grid cell is queued at most once, so the queue cannot overflow.
fn slope_distance<T: FlowingFluid + Sync + ?Sized>(
    fluid_impl: &T,
    world: &Arc<World>,
    fluid: &'static Fluid,
    start_pos: BlockPos,
    from: BlockDirection,
) -> i32 {
    let reach = fluid_impl.get_max_flow_distance(world);
    let cell = |pos: BlockPos| {
        ((pos.0.z - start_pos.0.z + MAX_REACH) * GRID + pos.0.x - start_pos.0.x + MAX_REACH)
            as usize
    };

    let mut visited = [false; CELLS];
    visited[cell(start_pos)] = true;
    // (position, pass, direction it was entered from)
    let mut queue = [(start_pos, 0, from); CELLS];
    let (mut head, mut tail) = (0, 1);
    queue[0] = (start_pos, 0, from);

    while head < tail {
        let (pos, pass, from) = queue[head];
        head += 1;
        let state = world.get_block_state(&pos);

        for direction in HORIZONTAL {
            if direction == from {
                continue;
            }
            let next_pos = pos.offset(direction.to_offset());
            if visited[cell(next_pos)] {
                continue;
            }
            let next = world.get_block_state(&next_pos);
            if !can_pass_through(fluid_impl, fluid, &pos, state, direction, &next_pos, next) {
                continue;
            }
            if is_hole(fluid_impl, world, fluid, &next_pos, next) {
                return pass + 1;
            }
            if pass + 1 < reach {
                visited[cell(next_pos)] = true;
                queue[tail] = (next_pos, pass + 1, direction.opposite());
                tail += 1;
            }
        }
    }

    1000
}
