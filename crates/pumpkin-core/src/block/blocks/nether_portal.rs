use std::sync::Arc;

use pumpkin_data::{
    Block, BlockState, BlockStateId, Rotation,
    block_properties::{Axis, HorizontalAxis, NetherPortalLikeProperties},
    dimension::Dimension,
    entity::EntityType,
    environment_attribute::EnvironmentAttribute,
};
use pumpkin_macros::pumpkin_block;
use pumpkin_util::{
    GameMode,
    math::{position::BlockPos, vector3::Vector3, wrap_degrees},
};
use rand::RngExt;
use uuid::Uuid;

use crate::{
    block::{
        BlockBehaviour, GetStateForNeighborUpdateArgs, OnEntityCollisionArgs, OnStateReplacedArgs,
        RandomTickArgs,
    },
    entity::{
        EntityBase,
        mob::spawn::{EntitySpawnReason, finalize_spawn},
        r#type::from_type,
    },
    world::{
        World,
        natural_spawner::{any_player_close_enough_for_spawning, is_valid_spawn_floor},
        portal::{PortalType, nether::NetherPortal},
    },
};

#[pumpkin_block("minecraft:nether_portal")]
pub struct NetherPortalBlock;

impl NetherPortalBlock {
    /// Gets the portal delay time based on entity type and gamemode
    #[must_use]
    pub fn get_portal_time(world: &Arc<World>, entity: &dyn EntityBase) -> u32 {
        let entity_type = entity.get_entity().entity_type;
        let level_info = world.level_info.load();
        match entity_type.id {
            id if id == EntityType::PLAYER.id => (world
                .get_player_by_id(entity.get_entity().entity_id))
            .map_or(80, |player| match player.gamemode.load() {
                GameMode::Creative => {
                    level_info.game_rules.players_nether_portal_creative_delay as u32
                }
                _ => level_info.game_rules.players_nether_portal_default_delay as u32,
            }),
            _ => 0,
        }
    }

    /// Vanilla `EntityTypes.ZOMBIFIED_PIGLIN.spawn(level, pos.above(), EntitySpawnReason.STRUCTURE)`
    /// in `NetherPortalBlock.randomTick`.
    fn spawn_zombified_piglin(world: &Arc<World>, pos: &BlockPos) -> bool {
        let mut bottom_pos = *pos;
        while bottom_pos.0.y >= world.min_y && world.get_block(&bottom_pos) == &Block::NETHER_PORTAL
        {
            bottom_pos = bottom_pos.down();
        }

        if !is_valid_spawn_floor(
            world.get_block_state(&bottom_pos),
            &EntityType::ZOMBIFIED_PIGLIN,
        ) {
            return false;
        }

        let spawn_pos = Vector3::new(
            f64::from(bottom_pos.0.x) + 0.5,
            f64::from(bottom_pos.0.y + 1),
            f64::from(bottom_pos.0.z) + 0.5,
        );
        let mob = from_type(
            &EntityType::ZOMBIFIED_PIGLIN,
            spawn_pos,
            world,
            Uuid::new_v4(),
        );
        let yaw = wrap_degrees(rand::rng().random::<f32>() * 360.0);
        let entity = mob.get_entity();
        entity.set_rotation(yaw, 0.0);
        entity.body_yaw.store(yaw);
        finalize_spawn(&mob, world, EntitySpawnReason::Structure, None);
        entity.set_portal_cooldown();

        if !world.spawn_entity(mob.clone()) {
            return false;
        }
        if let Some(m) = mob.get_mob() {
            m.play_ambient_sound();
        }
        if let Some(vehicle) = entity.get_vehicle() {
            vehicle.get_entity().set_portal_cooldown();
        }
        true
    }
}

impl BlockBehaviour for NetherPortalBlock {
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        let direction_axis = args.direction.to_axis();
        let state_axis = NetherPortalLikeProperties::from_state_id(args.state_id).axis;
        // Convert HorizontalAxis to Axis for comparison
        let state_axis_full: Axis = match state_axis {
            HorizontalAxis::X => Axis::X,
            HorizontalAxis::Z => Axis::Z,
        };
        // Vanilla logic: keep portal if direction is horizontal AND different from portal axis
        let is_horizontal_and_different =
            args.direction.is_horizontal() && direction_axis != state_axis_full;
        if is_horizontal_and_different
            || args.neighbor_state_id == args.state_id
            || NetherPortal::get_on_axis(args.world, args.position, state_axis)
                .is_some_and(|e| e.was_already_valid())
        {
            return args.state_id;
        }
        Block::AIR.default_state.id
    }

    fn random_tick(&self, args: RandomTickArgs<'_>) {
        if !args.world.should_spawn_monsters()
            || !args.world.environment_attributes().get_value_bool(
                EnvironmentAttribute::GameplayNetherPortalSpawnsPiglin,
                args.position,
            )
        {
            return;
        }

        let difficulty_id = args.world.level_info.load().difficulty as u32;
        if rand::rng().random_range(0..2000) >= difficulty_id
            || !any_player_close_enough_for_spawning(args.world, args.position)
        {
            return;
        }

        Self::spawn_zombified_piglin(args.world, args.position);
    }

    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        let target = if args.world.dimension.minecraft_name == Dimension::THE_NETHER.minecraft_name
        {
            Dimension::OVERWORLD
        } else {
            Dimension::THE_NETHER
        };
        let target_world = args.world.server.upgrade().map_or_else(
            || args.server.get_world_from_dimension(&target),
            |server| server.get_linked_world(args.world, &target),
        );

        if Arc::ptr_eq(&target_world, args.world) {
            return;
        }

        tracing::debug!(
            "Nether portal collision at {:?}, targeting world {:?}",
            args.position,
            target_world.dimension.minecraft_name
        );
        args.entity.get_entity().try_use_portal(
            args.entity,
            target_world,
            *args.position,
            PortalType::Nether,
        );
    }

    fn on_state_replaced(&self, args: OnStateReplacedArgs<'_>) {
        // Remove from POI storage when portal block is replaced
        let mut poi_storage = args
            .world
            .portal_poi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        poi_storage.remove(args.position);
    }

    fn rotate(
        &self,
        block: &Block,
        state_id: BlockStateId,
        rotation: Rotation,
    ) -> &'static BlockState {
        match rotation {
            Rotation::Clockwise90 | Rotation::CounterClockwise90 => {
                let mut props = NetherPortalLikeProperties::from_state_id(state_id);
                props.axis = match props.axis {
                    HorizontalAxis::X => HorizontalAxis::Z,
                    HorizontalAxis::Z => HorizontalAxis::X,
                };
                let new_state_id = props.to_state_id(block);
                BlockState::from_id(new_state_id)
            }
            _ => BlockState::from_id(state_id),
        }
    }
}
