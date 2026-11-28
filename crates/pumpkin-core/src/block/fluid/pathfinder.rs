use super::physics;
use crate::block::fluid::flowing_trait::{self, FlowingFluid};
use crate::world::World;
use pumpkin_data::{
    Block, BlockDirection,
    fluid::{Falling, FlowingFluidProperties, Fluid, Level},
};
use pumpkin_util::math::position::BlockPos;
use std::sync::Arc;

/// Checks if a position has a hole (downward flow opportunity) below it.
fn is_hole<T: FlowingFluid + ?Sized>(
    fluid_impl: &T,
    world: &Arc<World>,
    fluid: &'static Fluid,
    pos: &BlockPos,
) -> bool {
    let below_pos = pos.down();
    let below_state = world.get_block_state(&below_pos);
    let below_block = Block::from_state_id(below_state.id);
    let state = world.get_block_state(pos);
    physics::can_pass_through_wall(BlockDirection::Down, state, pos, below_state, &below_pos)
        && (fluid_impl.has_fluid_at(fluid, below_state.id)
            || physics::can_hold_fluid(below_state, below_block, fluid))
}

/// Determines valid spread directions for fluid flow using hole-first priority.
///
/// - Holes (downward flow opportunities) get distance 0 priority
/// - All directions with equal minimum distance are returned
/// - One entry per horizontal direction that receives fluid
pub fn get_spread<T: FlowingFluid + Sync + ?Sized>(
    fluid_impl: &T,
    world: &Arc<World>,
    fluid: &'static Fluid,
    block_pos: &BlockPos,
) -> [Option<(BlockDirection, FlowingFluidProperties)>; 4] {
    let mut min_dist = 1000;
    let mut result = [None; 4];

    for (slot, direction) in [
        BlockDirection::North,
        BlockDirection::South,
        BlockDirection::West,
        BlockDirection::East,
    ]
    .into_iter()
    .enumerate()
    {
        let side_pos = block_pos.offset(direction.to_offset());
        let side_state = world.get_block_state(&side_pos);
        let side_state_id = side_state.id;
        let side_block = Block::from_state_id(side_state.id);

        let side_fluid_props = fluid_impl.get_effective_props(fluid, side_state_id);

        // Check if we can pass through (not a solid source block or waterlogged)
        if !physics::can_be_replaced(side_state, side_block, fluid)
            || !physics::can_pass_through_wall(
                direction,
                world.get_block_state(block_pos),
                block_pos,
                side_state,
                &side_pos,
            )
            || side_fluid_props
                .as_ref()
                .is_some_and(|p| p.level == Level::L8 && p.falling != Falling::True)
        {
            continue;
        }

        // Skip if no valid fluid state for this position
        let Some(new_fluid_props) = fluid_impl.get_new_liquid(world, fluid, &side_pos) else {
            continue;
        };

        // Holes get distance 0
        let slope_dist = if is_hole(fluid_impl, world, fluid, &side_pos) {
            0
        } else {
            get_in_flow_down_distance_iterative(
                fluid_impl,
                world,
                fluid,
                side_pos,
                direction.opposite(),
            )
        };

        // Clear results if we find a shorter path
        if slope_dist < min_dist {
            result = [None; 4];
        }

        // Add all directions with equal minimum distance
        if slope_dist <= min_dist {
            // Check if the fluid at this position can be replaced
            let can_replace = flowing_trait::can_be_replaced_with(
                fluid,
                side_state,
                direction,
            );

            if can_replace {
                result[slot] = Some((direction, new_fluid_props));
            }

            min_dist = slope_dist;
        }
    }
    result
}

/// Largest pass value checked by vanilla's recursive slope search.
const MAX_REACH: i32 = Fluid::MAX_SLOPE_FIND_DISTANCE as i32;
/// Grid around the start holding every node within reach.
const GRID: i32 = 2 * MAX_REACH + 1;
const CELLS: usize = (GRID * GRID) as usize;

/// BFS distance to the nearest hole, 1000 if none is within reach.
///
/// Each grid cell is queued at most once, so the queue cannot overflow.
pub fn get_in_flow_down_distance_iterative<T: FlowingFluid + Sync + ?Sized>(
    fluid_impl: &T,
    world: &Arc<World>,
    fluid: &'static Fluid,
    start_pos: BlockPos,
    initial_exclude_dir: BlockDirection,
) -> i32 {
    let reach = fluid_impl.get_max_flow_distance(world);
    let cell = |pos: BlockPos| {
        ((pos.0.z - start_pos.0.z + MAX_REACH) * GRID + pos.0.x - start_pos.0.x + MAX_REACH)
            as usize
    };

    let mut visited = [false; CELLS];
    visited[cell(start_pos)] = true;
    let mut queue = [(start_pos, 0); CELLS];
    let (mut head, mut tail) = (0, 0);
    for direction in [
        BlockDirection::North,
        BlockDirection::South,
        BlockDirection::West,
        BlockDirection::East,
    ] {
        if direction == initial_exclude_dir {
            continue;
        }
        let next_pos = start_pos.offset(direction.to_offset());
        let next_state = world.get_block_state(&next_pos);
        let next_block = Block::from_state_id(next_state.id);
        if !physics::can_hold_fluid(next_state, next_block, fluid)
            || !physics::can_pass_through_wall(
                direction,
                world.get_block_state(&start_pos),
                &start_pos,
                next_state,
                &next_pos,
            )
            || fluid_impl
                .get_effective_props(fluid, next_state.id)
                .is_some_and(|props| props.level == Level::L8 && props.falling == Falling::False)
        {
            continue;
        }
        visited[cell(next_pos)] = true;
        queue[tail] = (next_pos, 1);
        tail += 1;
    }

    while head < tail {
        let (pos, distance) = queue[head];
        head += 1;

        let below_state = world.get_block_state(&pos.down());
        let below_block = Block::from_state_id(below_state.id);
        let current_state = world.get_block_state(&pos);
        let below_pos = pos.down();
        if physics::can_pass_through_wall(
            BlockDirection::Down,
            current_state,
            &pos,
            below_state,
            &below_pos,
        ) && (fluid_impl.has_fluid_at(fluid, below_state.id)
            || physics::can_hold_fluid(below_state, below_block, fluid))
        {
            return distance;
        }
        if distance == reach {
            continue;
        }

        for direction in [
            BlockDirection::North,
            BlockDirection::South,
            BlockDirection::West,
            BlockDirection::East,
        ] {
            let next_pos = pos.offset(direction.to_offset());
            if visited[cell(next_pos)] {
                continue;
            }

            let next_state = world.get_block_state(&next_pos);
            let next_block = Block::from_state_id(next_state.id);
            if !physics::can_hold_fluid(next_state, next_block, fluid)
                || !physics::can_pass_through_wall(
                    direction,
                    world.get_block_state(&pos),
                    &pos,
                    next_state,
                    &next_pos,
                )
            {
                continue;
            }

            // Source blocks (including waterlogged) block horizontal pathfinding
            if fluid_impl
                .get_effective_props(fluid, next_state.id)
                .is_some_and(|p| p.level == Level::L8 && p.falling == Falling::False)
            {
                continue;
            }

            visited[cell(next_pos)] = true;
            queue[tail] = (next_pos, distance + 1);
            tail += 1;
        }
    }

    1000
}
