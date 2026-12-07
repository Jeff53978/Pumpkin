use pumpkin_data::{Block, block_properties::OakLeavesLikeProperties};
use pumpkin_gametest::{GameTestContext, GameTestError, GameTestResult};
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};

use crate::entity::ai::brain::memory::types;
use crate::entity::passive::villager::VillagerEntity;
use crate::server::server_test_manager::server_world;

pub(super) async fn test_snow_golem_snow_trail_support(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    test.set_block_default(&BlockPos::new(2, 0, 1), &Block::ICE)
        .await?;
    let mut leaves = OakLeavesLikeProperties::from_state_id(Block::OAK_LEAVES.default_state.id);
    leaves.persistent = true;
    test.set_block(
        &BlockPos::new(1, 0, 2),
        leaves.to_state_id(&Block::OAK_LEAVES),
    )
    .await?;
    test.set_block_default(&BlockPos::new(2, 0, 2), &Block::STONE_SLAB)
        .await?;
    test.execute_command(
        &BlockPos::new(2, 1, 2),
        "summon minecraft:snow_golem ~-0.5 ~ ~-0.5 {NoAI:1b,NoGravity:1b}",
    )
    .await?;
    test.start_sequence()
        .then_idle(5)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(1, 1, 1), &Block::SNOW)
                .await?;
            test.assert_block_present(&BlockPos::new(1, 1, 2), &Block::SNOW)
                .await?;
            test.assert_block_present(&BlockPos::new(2, 1, 1), &Block::AIR)
                .await?;
            test.assert_block_present(&BlockPos::new(2, 1, 2), &Block::AIR)
                .await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_snow_golem_pattern_spawns(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;

    let base_pos = BlockPos::new(2, 1, 2);
    let mid_pos = BlockPos::new(2, 2, 2);
    let head_pos = BlockPos::new(2, 3, 2);

    test.set_block_default(&base_pos, &Block::SNOW_BLOCK)
        .await?;
    test.set_block_default(&mid_pos, &Block::SNOW_BLOCK).await?;
    test.set_block_default(&head_pos, &Block::CARVED_PUMPKIN)
        .await?;

    test.assert_block_present(&base_pos, &Block::AIR).await?;
    test.assert_block_present(&mid_pos, &Block::AIR).await?;
    test.assert_block_present(&head_pos, &Block::AIR).await?;
    test.assert_entity_present("minecraft:snow_golem").await?;

    test.succeed();
    Ok(())
}

pub(super) async fn test_iron_golem_pattern_spawns(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;

    let base_pos = BlockPos::new(2, 1, 2);
    let mid_pos = BlockPos::new(2, 2, 2);
    let left_arm = BlockPos::new(1, 2, 2);
    let right_arm = BlockPos::new(3, 2, 2);
    let head_pos = BlockPos::new(2, 3, 2);

    test.set_block_default(&base_pos, &Block::IRON_BLOCK)
        .await?;
    test.set_block_default(&mid_pos, &Block::IRON_BLOCK).await?;
    test.set_block_default(&left_arm, &Block::IRON_BLOCK)
        .await?;
    test.set_block_default(&right_arm, &Block::IRON_BLOCK)
        .await?;
    test.set_block_default(&head_pos, &Block::CARVED_PUMPKIN)
        .await?;

    for pos in [base_pos, mid_pos, left_arm, right_arm, head_pos] {
        test.assert_block_present(&pos, &Block::AIR).await?;
    }
    test.assert_entity_present("minecraft:iron_golem").await?;

    test.succeed();
    Ok(())
}

pub(super) async fn test_wither_pattern_spawns(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;

    let base_pos = BlockPos::new(2, 1, 2);
    let mid_pos = BlockPos::new(2, 2, 2);
    let left_arm = BlockPos::new(1, 2, 2);
    let right_arm = BlockPos::new(3, 2, 2);
    let left_skull = BlockPos::new(1, 3, 2);
    let right_skull = BlockPos::new(3, 3, 2);
    let center_skull = BlockPos::new(2, 3, 2);

    for pos in [base_pos, mid_pos, left_arm, right_arm] {
        test.set_block_default(&pos, &Block::SOUL_SAND).await?;
    }
    for pos in [left_skull, right_skull, center_skull] {
        test.set_block_default(&pos, &Block::WITHER_SKELETON_SKULL)
            .await?;
    }

    for pos in [
        base_pos,
        mid_pos,
        left_arm,
        right_arm,
        left_skull,
        right_skull,
        center_skull,
    ] {
        test.assert_block_present(&pos, &Block::AIR).await?;
    }
    test.assert_entity_present("minecraft:wither").await?;

    test.succeed();
    Ok(())
}

/// Three villagers that slept recently and see a zombie agree on an iron golem, like an iron farm.
pub(super) async fn test_villagers_scared_by_zombie_spawn_iron_golem(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(15, 10, 15).await?;
    test.build_floor(15, 15, &Block::STONE).await?;
    // A pen two blocks high keeps the villagers in place while they can still see over it.
    for x in 4..=8 {
        for z in 6..=8 {
            if z == 7 && (5..=7).contains(&x) {
                continue;
            }
            for y in 1..=2 {
                test.set_block_default(&BlockPos::new(x, y, z), &Block::GLASS)
                    .await?;
            }
        }
    }
    test.set_block_default(&BlockPos::new(6, 6, 11), &Block::STONE)
        .await?;
    let world = server_world(&test)?;
    let now = world.get_world_age();
    for x in [5.5, 6.5, 7.5] {
        let handle = test
            .spawn_entity("minecraft:villager", Vector3::new(x, 1.0, 7.5))
            .await?;
        let entity = world
            .get_entity_by_id(handle.entity_id())
            .ok_or_else(|| GameTestError::World("Villager is missing".to_string()))?;
        let villager = entity
            .cast_any()
            .downcast_ref::<VillagerEntity>()
            .ok_or_else(|| GameTestError::World("Spawned entity is not a villager".to_string()))?;
        villager.mob_entity.with_brain(villager, |brain| {
            brain.set(types::LAST_SLEPT, now);
        });
    }
    test.spawn_entity("minecraft:zombie", Vector3::new(6.5, 7.0, 11.5))
        .await?
        .set_no_ai(true)?;
    test.succeed_when(|test| async move { test.assert_entity_present("minecraft:iron_golem").await })
}
