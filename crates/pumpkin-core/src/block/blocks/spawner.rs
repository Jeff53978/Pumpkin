use std::sync::Arc;

use crate::block::entities::mob_spawner::MobSpawnerBlockEntity;
use crate::entity::experience_orb::ExperienceOrbEntity;
use crate::world::World;
use pumpkin_data::Block;
use pumpkin_macros::pumpkin_block;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;

use crate::block::{BlockBehaviour, BrokenArgs, ExplodeArgs, OnSyncedBlockEventArgs, PlacedArgs};

#[pumpkin_block("minecraft:spawner")]
pub struct SpawnerBlock;

impl SpawnerBlock {
    fn pop_experience(world: &Arc<World>, position: &BlockPos) {
        if world.level_info.load().game_rules.block_drops {
            let xp_count = 15 + rand::random_range(0..15) + rand::random_range(0..15);
            ExperienceOrbEntity::spawn(world, position.to_centered_f64(), xp_count);
        }
    }
}

impl BlockBehaviour for SpawnerBlock {
    fn on_synced_block_event(&self, _args: OnSyncedBlockEventArgs<'_>) -> bool {
        true
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        {
            let spawner_block_entity = MobSpawnerBlockEntity::new(*args.position, None);
            args.world.add_block_entity(Arc::new(spawner_block_entity));
        }
    }

    fn broken(&self, args: BrokenArgs<'_>) {
        if args.player.gamemode.load() != GameMode::Creative
            && args
                .player
                .can_harvest(args.state, Block::from_state_id(args.state.id))
        {
            Self::pop_experience(args.world, args.position);
        }
    }

    fn explode(&self, args: ExplodeArgs<'_>) {
        if args.explosion.destroys_blocks() && args.explosion.drops_experience() {
            Self::pop_experience(args.world, args.position);
        }
    }
}
