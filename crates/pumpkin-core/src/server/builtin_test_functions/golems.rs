use pumpkin_data::{
    Block,
    block_properties::{BedPart, BedProperties, HorizontalFacing, OakLeavesLikeProperties},
    item::Item,
    item_stack::ItemStack,
};
use pumpkin_gametest::{GameTestContext, GameTestResult};
use pumpkin_util::{
    GameMode, Hand,
    math::{position::BlockPos, vector3::Vector3},
};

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
    for pos in [left_skull, right_skull] {
        test.set_block_default(&pos, &Block::WITHER_SKELETON_SKULL)
            .await?;
    }

    let player = test
        .spawn_simulated_player(
            "WitherBuilder",
            Vector3::new(2.5, 1.0, 0.5),
            GameMode::Creative,
        )
        .await?;
    player.set_held_item(Hand::Right, ItemStack::new(1, &Item::WITHER_SKELETON_SKULL))?;
    player.use_block(&test.absolute_pos(&center_skull), Hand::Right)?;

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

/// Villagers with beds sleep at night, and only then the zombie makes them summon a golem.
pub(super) async fn test_iron_farm_villagers_sleep_then_spawn_golem(
    test: GameTestContext,
) -> GameTestResult<()> {
    // A golem may spawn up to eight blocks from a villager. The floor covers all of that, as one
    // landing outside the structure would go unseen and stop the villagers from making another.
    test.set_dimensions(25, 10, 25).await?;
    test.build_floor(25, 25, &Block::STONE).await?;
    for x in 8..=14 {
        for z in 10..=14 {
            if (9..=13).contains(&x) && (11..=13).contains(&z) {
                continue;
            }
            for y in 1..=2 {
                test.set_block_default(&BlockPos::new(x, y, z), &Block::GLASS)
                    .await?;
            }
        }
    }
    for x in [9, 11, 13] {
        for (z, part) in [(12, BedPart::Head), (13, BedPart::Foot)] {
            let mut bed = BedProperties::default(&Block::WHITE_BED);
            bed.facing = HorizontalFacing::North;
            bed.part = part;
            test.set_block(&BlockPos::new(x, 1, z), bed.to_state_id(&Block::WHITE_BED))
                .await?;
        }
    }
    test.set_block_default(&BlockPos::new(11, 6, 16), &Block::STONE)
        .await?;
    test.execute_command(&BlockPos::new(0, 1, 0), "time set 13000")
        .await?;
    for x in [9.5, 11.5, 13.5] {
        test.spawn_entity("minecraft:villager", Vector3::new(x, 1.0, 11.5))
            .await?;
    }
    test.spawn_entity("minecraft:zombie", Vector3::new(11.5, 7.0, 16.5))
        .await?
        .set_no_ai(true)?;
    test.start_sequence()
        .then_wait_until(
            |test| async move { test.assert_entity_present("minecraft:iron_golem").await },
        )
        .then_execute(|test| async move {
            test.execute_command(
                &BlockPos::new(0, 1, 0),
                "kill @e[type=minecraft:iron_golem]",
            )
            .await
            .map(|_| ())
        })
        .then_wait_until(|test| async move {
            test.assert_entity_not_present("minecraft:iron_golem").await
        })
        .then_wait_until(
            |test| async move { test.assert_entity_present("minecraft:iron_golem").await },
        )
        .then_succeed();
    Ok(())
}

/// A snowball does no damage, but it still makes the creeper target the snow golem that threw it.
pub(super) async fn test_creeper_targets_snow_golem_that_hit_it(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(11, 5, 11).await?;
    test.build_floor(11, 11, &Block::STONE).await?;
    // Walls keep mobs and players of neighbouring tests out of sight, the roof keeps rain off.
    for x in 0..11 {
        for z in 0..11 {
            let wall = x == 0 || z == 0 || x == 10 || z == 10;
            for y in 1..=4 {
                if wall || y == 4 {
                    test.set_block_default(&BlockPos::new(x, y, z), &Block::GLASS)
                        .await?;
                }
            }
        }
    }
    let golem = test
        .spawn_entity("minecraft:snow_golem", Vector3::new(2.5, 1.0, 5.5))
        .await?
        .entity_id();
    let creeper = test
        .spawn_entity("minecraft:creeper", Vector3::new(8.5, 1.0, 5.5))
        .await?
        .entity_id();
    protect_snow_golems_from_melting(&test).await?;
    test.succeed_when(move |test| async move {
        let world = server_world(&test)?;
        let target = world.get_entity_by_id(creeper).and_then(|entity| {
            entity
                .get_mob()
                .and_then(|mob| mob.get_mob_entity().get_target())
        });
        test.assert_true(
            target.is_some_and(|target| target.get_entity().entity_id == golem),
            "Creeper does not target the snow golem",
        )
    })
}

/// A creeper still walks towards a snow golem it cannot reach, along a partial path.
pub(super) async fn test_creeper_approaches_unreachable_snow_golem(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(11, 8, 11).await?;
    test.build_floor(11, 11, &Block::STONE).await?;
    for y in 1..=4 {
        test.set_block_default(&BlockPos::new(2, y, 5), &Block::STONE)
            .await?;
    }
    // A roof keeps rain off the snow golem.
    for x in 0..11 {
        for z in 0..11 {
            test.set_block_default(&BlockPos::new(x, 7, z), &Block::GLASS)
                .await?;
        }
    }
    test.spawn_entity("minecraft:snow_golem", Vector3::new(2.5, 5.0, 5.5))
        .await?;
    test.spawn_entity("minecraft:creeper", Vector3::new(9.5, 1.0, 5.5))
        .await?;
    protect_snow_golems_from_melting(&test).await?;
    test.succeed_when(|test| async move {
        test.assert_entity_present_in_box(
            "minecraft:creeper",
            BlockPos::new(1, 1, 4),
            BlockPos::new(4, 2, 7),
        )
        .await
    })
}

/// Test structures can land in a hot biome, where snow golems melt.
async fn protect_snow_golems_from_melting(test: &GameTestContext) -> GameTestResult<()> {
    test.execute_command(
        &BlockPos::new(0, 1, 0),
        "effect give @e[type=minecraft:snow_golem,distance=..16] minecraft:fire_resistance infinite 0 true",
    )
    .await
    .map(|_| ())
}
