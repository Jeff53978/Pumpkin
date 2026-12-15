use super::{pathfinder, physics};
use crate::world::World;
pub use pumpkin_data::fluid::FlowingFluidProperties;
use pumpkin_data::{
    Block, BlockDirection, BlockState, BlockStateId,
    fluid::{Falling, Fluid, FluidFlow, Level},
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::{tick::TickPriority, world::BlockFlags};
use std::sync::Arc;

/// Vanilla `Direction.Plane.HORIZONTAL` order.
pub(crate) const HORIZONTAL: [BlockDirection; 4] = [
    BlockDirection::North,
    BlockDirection::East,
    BlockDirection::South,
    BlockDirection::West,
];

/// Vanilla `FluidState.isSource`.
#[must_use]
pub const fn is_source(props: FlowingFluidProperties) -> bool {
    matches!(props.level, Level::L8) && matches!(props.falling, Falling::False)
}

/// Vanilla `FluidState.getAmount`. `LiquidBlock` gives every falling state amount 8.
#[must_use]
pub fn amount(props: FlowingFluidProperties) -> i32 {
    if props.falling == Falling::True {
        8
    } else {
        i32::from(props.level.to_index()) + 1
    }
}

#[allow(async_fn_in_trait)]
pub trait FlowingFluid: Send + Sync {
    /// Flowing fluid of this family.
    fn fluid(&self) -> &'static Fluid;

    fn flow(&self, world: &World) -> FluidFlow {
        self.fluid().flow_in(world.dimension.fast_lava)
    }

    /// Vanilla `getDropOff`.
    fn get_level_decrease_per_block(&self, world: &World) -> i32 {
        self.flow(world).drop_off.into()
    }

    /// Vanilla `getTickDelay`.
    fn get_flow_speed(&self, world: &World) -> u8 {
        self.flow(world).tick_delay
    }

    /// Vanilla `getSpreadDelay`.
    fn get_spread_delay(
        &self,
        world: &Arc<World>,
        _pos: &BlockPos,
        _old: FlowingFluidProperties,
        _new: Option<FlowingFluidProperties>,
    ) -> u8 {
        self.get_flow_speed(world)
    }

    fn get_source(&self, falling: bool) -> FlowingFluidProperties {
        self.get_flowing(Level::L8, falling)
    }

    fn get_flowing(&self, level: Level, falling: bool) -> FlowingFluidProperties {
        FlowingFluidProperties {
            level,
            falling: if falling {
                Falling::True
            } else {
                Falling::False
            },
        }
    }

    /// Vanilla `getSlopeFindDistance`.
    fn get_max_flow_distance(&self, world: &World) -> i32 {
        i32::from(self.flow(world).slope_find_distance)
    }

    fn can_convert_to_source(&self, world: &Arc<World>) -> bool;

    /// Vanilla `beforeDestroyingBlock`: water drops the block it washes away.
    fn before_destroying_block(&self, world: &Arc<World>, pos: &BlockPos) {
        world.break_block(pos, None, BlockFlags::NOTIFY_ALL);
    }

    /// Returns true if `state_id` holds this fluid, also as a waterlogged block.
    fn has_fluid_at(&self, fluid: &'static Fluid, state_id: BlockStateId) -> bool {
        self.get_effective_props(fluid, state_id).is_some()
    }

    /// Vanilla `getFluidState()` restricted to this fluid. Waterlogged blocks, kelp, seagrass
    /// and bubble columns hold a water source.
    fn get_effective_props(
        &self,
        fluid: &'static Fluid,
        state_id: BlockStateId,
    ) -> Option<FlowingFluidProperties> {
        if let Some(props) = FlowingFluidProperties::from_state_id(state_id, fluid) {
            return Some(props);
        }
        if fluid.matches_type(&Fluid::WATER) {
            let block = Block::from_state_id(state_id);
            if block.is_waterlogged(state_id) || physics::is_always_water_filled(block) {
                return Some(self.get_source(false));
            }
        }
        None
    }

    /// Vanilla `isSourceBlockOfThisType`.
    fn is_source_of_this_type(&self, fluid: &'static Fluid, state_id: BlockStateId) -> bool {
        self.get_effective_props(fluid, state_id)
            .is_some_and(is_source)
    }

    /// Whether `new` is `Fluids.WATER`, the only fluid a waterloggable block accepts.
    fn is_water_source(&self, fluid: &'static Fluid, new: Option<FlowingFluidProperties>) -> bool {
        fluid.matches_type(&Fluid::WATER) && new.is_some_and(is_source)
    }

    /// Vanilla `FluidState.canBeReplacedWith` for the fluid in `target`, replaced by this fluid
    /// (or by nothing when `new_is_fluid` is false).
    fn can_be_replaced_with(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
        target: &BlockState,
        new_is_fluid: bool,
        direction: BlockDirection,
    ) -> bool {
        let (target_fluid, target_state) = Fluid::fluid_state_of(target.id);
        if target_state.is_empty {
            return true;
        }
        let new_is_water = new_is_fluid && fluid.matches_type(&Fluid::WATER);
        if target_fluid.matches_type(&Fluid::WATER) {
            // WaterFluid
            return direction == BlockDirection::Down && !new_is_water;
        }
        if target_fluid.matches_type(&Fluid::LAVA) {
            // LavaFluid: getHeight is 1 below more lava
            let height = if world.get_fluid(&pos.up()).matches_type(&Fluid::LAVA) {
                1.0
            } else {
                target_state.height
            };
            return height >= 0.444_444_45 && new_is_water;
        }
        false
    }

    /// Vanilla `canMaybePassThrough`.
    fn can_maybe_pass_through(
        &self,
        fluid: &'static Fluid,
        pos: &BlockPos,
        state: &BlockState,
        direction: BlockDirection,
        target_pos: &BlockPos,
        target: &BlockState,
    ) -> bool {
        !self.is_source_of_this_type(fluid, target.id)
            && physics::can_hold_any_fluid(target)
            && physics::can_pass_through_wall(direction, state, pos, target, target_pos)
    }

    /// Vanilla `isWaterHole`.
    fn is_water_hole(
        &self,
        fluid: &'static Fluid,
        pos: &BlockPos,
        state: &BlockState,
        below_pos: &BlockPos,
        below: &BlockState,
    ) -> bool {
        physics::can_pass_through_wall(BlockDirection::Down, state, pos, below, below_pos)
            && (self.has_fluid_at(fluid, below.id)
                || (physics::can_hold_any_fluid(below)
                    && physics::can_hold_specific_fluid(below, false)))
    }

    /// Vanilla `FlowingFluid.tick`.
    fn on_scheduled_tick_internal(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        block_pos: &BlockPos,
    ) {
        let state_id = world.get_block_state_id(block_pos);
        let Some(current) = self.get_effective_props(fluid, state_id) else {
            return;
        };
        let mut state = state_id.to_state();
        let mut props = current;

        if !is_source(current) {
            let new = self.get_new_liquid(world, fluid, block_pos);
            let delay = self.get_spread_delay(world, block_pos, current, new);
            match new {
                None => {
                    world.set_block_state(
                        block_pos,
                        Block::AIR.default_state.id,
                        BlockFlags::NOTIFY_ALL,
                    );
                    return;
                }
                Some(new) if new != current => {
                    let new_id = new.to_state_id(fluid);
                    world.set_block_state(block_pos, new_id, BlockFlags::NOTIFY_ALL);
                    world.schedule_fluid_tick(
                        Fluid::of_block_state(new_id),
                        *block_pos,
                        delay,
                        TickPriority::Normal,
                    );
                    state = new_id.to_state();
                    props = new;
                }
                Some(_) => {}
            }
        }

        self.spread(world, fluid, block_pos, state, props);
    }

    /// Vanilla `spread`: down first, then to the sides.
    fn spread(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
        state: &BlockState,
        props: FlowingFluidProperties,
    ) {
        let below_pos = pos.down();
        let below = world.get_block_state(&below_pos);
        if self.can_maybe_pass_through(fluid, pos, state, BlockDirection::Down, &below_pos, below) {
            let new_below = self.get_new_liquid(world, fluid, &below_pos);
            if self.can_be_replaced_with(
                world,
                fluid,
                &below_pos,
                below,
                new_below.is_some(),
                BlockDirection::Down,
            ) && physics::can_hold_specific_fluid(below, self.is_water_source(fluid, new_below))
            {
                self.spread_to(world, fluid, &below_pos, BlockDirection::Down, new_below);
                if self.source_neighbor_count(world, fluid, pos) >= 3 {
                    self.spread_to_sides(world, fluid, pos, state, props);
                }
                return;
            }
        }

        if is_source(props) || !self.is_water_hole(fluid, pos, state, &below_pos, below) {
            self.spread_to_sides(world, fluid, pos, state, props);
        }
    }

    /// Vanilla `spreadToSides`.
    fn spread_to_sides(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
        state: &BlockState,
        props: FlowingFluidProperties,
    ) {
        let neighbor = if props.falling == Falling::True {
            7
        } else {
            amount(props) - self.get_level_decrease_per_block(world)
        };
        if neighbor <= 0 {
            return;
        }
        for (direction, new) in pathfinder::get_spread(self, world, fluid, pos, state)
            .into_iter()
            .flatten()
        {
            let side_pos = pos.offset(direction.to_offset());
            self.spread_to(world, fluid, &side_pos, direction, new);
        }
    }

    /// Vanilla `sourceNeighborCount`.
    fn source_neighbor_count(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
    ) -> i32 {
        let mut count = 0;
        for direction in HORIZONTAL {
            let neighbor = world.get_block_state_id(&pos.offset(direction.to_offset()));
            if self.is_source_of_this_type(fluid, neighbor) {
                count += 1;
            }
        }
        count
    }

    /// Vanilla `getNewLiquid`: the fluid this position gets from its neighbors, `None` for
    /// empty.
    fn get_new_liquid(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
    ) -> Option<FlowingFluidProperties> {
        let state = world.get_block_state(pos);
        let mut highest_neighbor = 0;
        let mut neighbour_sources = 0;
        for direction in HORIZONTAL {
            let neighbor_pos = pos.offset(direction.to_offset());
            let neighbor = world.get_block_state(&neighbor_pos);
            let Some(neighbor_props) = self.get_effective_props(fluid, neighbor.id) else {
                continue;
            };
            if !physics::can_pass_through_wall(direction, state, pos, neighbor, &neighbor_pos) {
                continue;
            }
            if is_source(neighbor_props) {
                neighbour_sources += 1;
            }
            highest_neighbor = highest_neighbor.max(amount(neighbor_props));
        }

        if neighbour_sources >= 2 && self.can_convert_to_source(world) {
            let below = world.get_block_state(&pos.down());
            if below.is_solid() || self.is_source_of_this_type(fluid, below.id) {
                return Some(self.get_source(false));
            }
        }

        let above_pos = pos.up();
        let above = world.get_block_state(&above_pos);
        if self.has_fluid_at(fluid, above.id)
            && physics::can_pass_through_wall(BlockDirection::Up, state, pos, above, &above_pos)
        {
            return Some(self.get_flowing(Level::L8, true));
        }

        Level::from_amount(highest_neighbor - self.get_level_decrease_per_block(world))
            .map(|level| self.get_flowing(level, false))
    }

    /// Vanilla `spreadTo`. Lava overrides it to turn water below into stone.
    fn spread_to(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
        _direction: BlockDirection,
        target: Option<FlowingFluidProperties>,
    ) {
        self.place_fluid(world, fluid, pos, target);
    }

    /// The shared part of vanilla `FlowingFluid.spreadTo`.
    fn place_fluid(
        &self,
        world: &Arc<World>,
        fluid: &'static Fluid,
        pos: &BlockPos,
        target: Option<FlowingFluidProperties>,
    ) {
        let state = world.get_block_state(pos);

        // Before the replaced block breaks, so a cancel leaves it in place.
        // TODO: pass the source position as `from`, not the target.
        let replaced = Block::from_state_id(state.id);
        let event = crate::plugin::api::events::block::block_from_to::BlockFromToEvent::new(
            world.clone(),
            *pos,
            *pos,
            if fluid.matches_type(&Fluid::WATER) {
                &Block::WATER
            } else {
                &Block::LAVA
            },
        );
        if world.fire_block_event(pos, replaced, event).is_none() {
            return;
        }

        if physics::is_liquid_container(state) {
            // `SimpleWaterloggedBlock.placeLiquid`; kelp, seagrass and bubble columns refuse.
            if !state.is_waterlogged()
                && self.is_water_source(fluid, target)
                && let Some(waterlogged) = state.set_waterlogged(true)
            {
                world.set_block_state(pos, waterlogged.id, BlockFlags::NOTIFY_ALL);
                world.schedule_fluid_tick(
                    &Fluid::WATER,
                    *pos,
                    Fluid::WATER.flow_in(world.dimension.fast_lava).tick_delay,
                    TickPriority::Normal,
                );
            }
            return;
        }

        if !state.is_air() {
            self.before_destroying_block(world, pos);
        }
        let new_id = target.map_or(Block::AIR.default_state.id, |props| {
            props.to_state_id(fluid)
        });
        world.set_block_state(pos, new_id, BlockFlags::NOTIFY_ALL);
    }
}
