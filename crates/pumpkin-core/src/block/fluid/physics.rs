use pumpkin_data::tag::Taggable;
use pumpkin_data::{Block, BlockDirection, BlockState, tag};
use pumpkin_util::math::position::BlockPos;

/// Blocks whose `getFluidState` is always water in vanilla, so water neither replaces nor washes them away.
#[must_use]
pub fn is_always_water_filled(block: &Block) -> bool {
    block == &Block::KELP
        || block == &Block::KELP_PLANT
        || block == &Block::SEAGRASS
        || block == &Block::TALL_SEAGRASS
        || block == &Block::BUBBLE_COLUMN
}

/// Vanilla `LiquidBlockContainer`: waterloggable blocks, kelp, seagrass and bubble columns.
#[must_use]
pub fn is_liquid_container(state: &BlockState) -> bool {
    is_waterloggable(state) || is_always_water_filled(Block::from_state_id(state.id))
}

/// Whether the block has a `waterlogged` property.
#[must_use]
pub fn is_waterloggable(state: &BlockState) -> bool {
    state.is_waterlogged() || state.set_waterlogged(true).is_some()
}

/// Vanilla `FlowingFluid.canHoldAnyFluid`.
#[must_use]
pub fn can_hold_any_fluid(state: &BlockState) -> bool {
    is_liquid_container(state)
        || Block::from_state_id(state.id).has_tag(&tag::Block::MINECRAFT_WASHED_AWAY_BY_FLUIDS)
}

/// Vanilla `FlowingFluid.canHoldSpecificFluid`. Containers only take a water source
/// (`SimpleWaterloggedBlock.canPlaceLiquid`), so flowing water never waterlogs a block.
#[must_use]
pub fn can_hold_specific_fluid(state: &BlockState, new_is_water_source: bool) -> bool {
    if is_liquid_container(state) {
        is_waterloggable(state) && new_is_water_source
    } else {
        true
    }
}

/// Matches vanilla's `FlowingFluid.canPassThroughWall` for static block collision shapes.
pub fn can_pass_through_wall(
    direction: BlockDirection,
    source: &BlockState,
    source_pos: &BlockPos,
    target: &BlockState,
    target_pos: &BlockPos,
) -> bool {
    if source.is_full_cube() || target.is_full_cube() {
        return false;
    }

    let source_shapes: Vec<_> = source
        .get_block_collision_shapes_at(source_pos)
        .map(|shape| shape.at_pos(*source_pos))
        .collect();
    let target_shapes: Vec<_> = target
        .get_block_collision_shapes_at(target_pos)
        .map(|shape| shape.at_pos(*target_pos))
        .collect();
    if source_shapes.is_empty() && target_shapes.is_empty() {
        return true;
    }

    let (axis, plane, u_axis, v_axis, u_origin, v_origin) = match direction {
        BlockDirection::Down => (
            1,
            f64::from(source_pos.0.y),
            0,
            2,
            target_pos.0.x,
            target_pos.0.z,
        ),
        BlockDirection::Up => (
            1,
            f64::from(source_pos.0.y + 1),
            0,
            2,
            target_pos.0.x,
            target_pos.0.z,
        ),
        BlockDirection::North => (
            2,
            f64::from(source_pos.0.z),
            0,
            1,
            target_pos.0.x,
            target_pos.0.y,
        ),
        BlockDirection::South => (
            2,
            f64::from(source_pos.0.z + 1),
            0,
            1,
            target_pos.0.x,
            target_pos.0.y,
        ),
        BlockDirection::West => (
            0,
            f64::from(source_pos.0.x),
            2,
            1,
            target_pos.0.z,
            target_pos.0.y,
        ),
        BlockDirection::East => (
            0,
            f64::from(source_pos.0.x + 1),
            2,
            1,
            target_pos.0.z,
            target_pos.0.y,
        ),
    };

    let mut rectangles = Vec::new();
    for shape in source_shapes.iter().chain(&target_shapes) {
        let (min_axis, max_axis) = axis_bounds(shape, axis);
        if min_axis > plane || max_axis < plane {
            continue;
        }
        let (min_u, max_u) = axis_bounds(shape, u_axis);
        let (min_v, max_v) = axis_bounds(shape, v_axis);
        let min_u = (min_u - f64::from(u_origin)).clamp(0.0, 1.0);
        let max_u = (max_u - f64::from(u_origin)).clamp(0.0, 1.0);
        let min_v = (min_v - f64::from(v_origin)).clamp(0.0, 1.0);
        let max_v = (max_v - f64::from(v_origin)).clamp(0.0, 1.0);
        if min_u < max_u && min_v < max_v {
            rectangles.push((min_u, max_u, min_v, max_v));
        }
    }

    let mut u_edges = vec![0.0, 1.0];
    let mut v_edges = vec![0.0, 1.0];
    for &(min_u, max_u, min_v, max_v) in &rectangles {
        u_edges.extend([min_u, max_u]);
        v_edges.extend([min_v, max_v]);
    }
    u_edges.sort_by(f64::total_cmp);
    v_edges.sort_by(f64::total_cmp);
    u_edges.dedup();
    v_edges.dedup();

    let fully_occluded = u_edges.windows(2).all(|u| {
        v_edges.windows(2).all(|v| {
            let center_u = f64::midpoint(u[0], u[1]);
            let center_v = f64::midpoint(v[0], v[1]);
            rectangles.iter().any(|&(min_u, max_u, min_v, max_v)| {
                center_u >= min_u && center_u <= max_u && center_v >= min_v && center_v <= max_v
            })
        })
    });
    !fully_occluded
}

const fn axis_bounds(
    shape: &pumpkin_util::math::boundingbox::BoundingBox,
    axis: usize,
) -> (f64, f64) {
    match axis {
        0 => (shape.min.x, shape.max.x),
        1 => (shape.min.y, shape.max.y),
        _ => (shape.min.z, shape.max.z),
    }
}
