use pumpkin_data::block_properties::ScaffoldingLikeProperties;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::{Block, BlockDirection, BlockState, BlockStateId, HorizontalFacingExt};
use pumpkin_macros::pumpkin_block;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::{BlockAccessor, BlockFlags};

use crate::block::registry::can_replace_with_other_block;
use crate::block::{
    BlockBehaviour, CanPlaceAtArgs, CanUpdateAtArgs, GetStateForNeighborUpdateArgs, OnPlaceArgs,
    OnScheduledTickArgs, PlacedArgs,
};
use crate::entity::EntityBase;
use crate::entity::falling::FallingEntity;
use crate::entity::player::Player;
use crate::world::World;

const STABILITY_MAX_DISTANCE: u8 = 7;
const SHAPE_UNSTABLE_BOTTOM: BoundingBox =
    BoundingBox::new_array([0.0, 0.0, 0.0], [1.0, 0.125, 1.0]);
/// `EntityCollisionContext.isAbove` tolerance, a Java float.
const ABOVE_EPSILON: f64 = 1.0E-5f32 as f64;

/// Vanilla `ScaffoldingBlock.getCollisionShape`: solid from above unless the entity descends,
/// otherwise only the bottom plate of a hanging bottom block.
pub(crate) fn collision_shapes_for_entity<'a>(
    entity: &dyn EntityBase,
    state: &'a BlockState,
    position: &'a BlockPos,
) -> impl Iterator<Item = BoundingBox> + 'a {
    let entity = entity.get_entity();
    let height = entity.pos.load().y - f64::from(position.0.y);
    let stable = height > 1.0 - ABOVE_EPSILON && !entity.is_descending();
    let props = ScaffoldingLikeProperties::from_state_id(state.id);
    let bottom_plate = !stable && props.distance != 0 && props.bottom && height > -ABOVE_EPSILON;
    state
        .get_block_collision_shapes_at(position)
        .filter(move |_| stable)
        .chain(bottom_plate.then_some(SHAPE_UNSTABLE_BOTTOM))
}

#[pumpkin_block("minecraft:scaffolding")]
pub struct ScaffoldingBlock;

impl ScaffoldingBlock {
    #[must_use]
    pub fn get_distance(world: &dyn BlockAccessor, pos: &BlockPos) -> u8 {
        let below_pos = pos.down();
        let (below_block, below_state) = world.get_block_and_state(&below_pos);
        let mut min_dist = STABILITY_MAX_DISTANCE;
        if below_block == &Block::SCAFFOLDING {
            min_dist = ScaffoldingLikeProperties::from_state_id(below_state.id).distance;
        } else if below_state.is_side_solid(BlockDirection::Up) {
            return 0;
        }

        for dir in BlockDirection::horizontal() {
            let neighbor_pos = pos.offset(dir.to_offset());
            let (neighbor_block, neighbor_state) = world.get_block_and_state(&neighbor_pos);
            if neighbor_block == &Block::SCAFFOLDING {
                let dist = ScaffoldingLikeProperties::from_state_id(neighbor_state.id).distance;
                min_dist = min_dist.min(dist.saturating_add(1));
                if min_dist == 1 {
                    break;
                }
            }
        }
        min_dist
    }

    #[must_use]
    pub fn is_bottom(world: &dyn BlockAccessor, pos: &BlockPos, distance: u8) -> bool {
        distance > 0 && world.get_block(&pos.down()) != &Block::SCAFFOLDING
    }

    /// Vanilla `ScaffoldingBlockItem.updatePlacementContext`: used on scaffolding, the new block
    /// goes to the end of the row or tower. Returns the position and the clicked face there.
    #[must_use]
    pub fn placement_position(
        world: &World,
        player: &Player,
        position: BlockPos,
        clicked_face: BlockDirection,
        inside: bool,
    ) -> Option<(BlockPos, BlockDirection)> {
        if world.get_block(&position) != &Block::SCAFFOLDING {
            return (Self::get_distance(world, &position) != STABILITY_MAX_DISTANCE)
                .then_some((position, clicked_face));
        }

        let entity = player.get_entity();
        let direction = if entity.is_sneaking() {
            if inside {
                clicked_face.opposite()
            } else {
                clicked_face
            }
        } else if clicked_face == BlockDirection::Up {
            entity.get_horizontal_facing().to_block_direction()
        } else {
            BlockDirection::Up
        };

        let mut horizontal_distance = 0;
        let mut target = position.offset(direction.to_offset());
        while horizontal_distance < STABILITY_MAX_DISTANCE && world.is_in_build_limit(target) {
            let (block, state) = world.get_block_and_state(&target);
            if block != &Block::SCAFFOLDING {
                return can_replace_with_other_block(block, state).then_some((target, direction));
            }
            target = target.offset(direction.to_offset());
            if direction.is_horizontal() {
                horizontal_distance += 1;
            }
        }
        None
    }
}

impl BlockBehaviour for ScaffoldingBlock {
    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        Self::get_distance(args.block_accessor, args.position) < STABILITY_MAX_DISTANCE
    }

    // Vanilla `canBeReplaced`: true while holding scaffolding, the only time this is asked.
    fn can_update_at(&self, _args: CanUpdateAtArgs<'_>) -> bool {
        true
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let distance = Self::get_distance(args.world, args.position);
        let mut props = ScaffoldingLikeProperties::default(args.block);
        props.distance = distance;
        props.bottom = Self::is_bottom(args.world, args.position, distance);
        props.waterlogged = args.replacing.water_source();
        props.to_state_id(args.block)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let props = ScaffoldingLikeProperties::from_state_id(args.state_id);
        if props.waterlogged {
            args.world.schedule_fluid_tick(
                &Fluid::WATER,
                *args.position,
                pumpkin_data::fluid::Fluid::WATER.flow.tick_delay,
                TickPriority::Normal,
            );
        }
        args.world
            .schedule_block_tick(args.block, *args.position, 1, TickPriority::Normal);
        args.state_id
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state(args.position);
        let props = ScaffoldingLikeProperties::from_state_id(state.id);
        let distance = Self::get_distance(args.world.as_ref(), args.position);
        let mut new_props = props;
        new_props.distance = distance;
        new_props.bottom = Self::is_bottom(args.world.as_ref(), args.position, distance);
        let new_state_id = new_props.to_state_id(args.block);

        if new_props.distance == STABILITY_MAX_DISTANCE {
            if props.distance == STABILITY_MAX_DISTANCE {
                FallingEntity::replace_spawn(args.world, *args.position, new_state_id);
            } else {
                args.world
                    .break_block(args.position, None, BlockFlags::NOTIFY_ALL);
            }
        } else if state.id != new_state_id {
            args.world
                .set_block_state(args.position, new_state_id, BlockFlags::NOTIFY_ALL);
        }
    }
}
