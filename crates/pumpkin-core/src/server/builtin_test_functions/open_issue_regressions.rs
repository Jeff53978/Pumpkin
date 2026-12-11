//! One test per open upstream issue that states the expected vanilla behaviour. The matching
//! test instances are optional, so a bug that is still open does not fail the whole run.

use pumpkin_data::Block;
use pumpkin_gametest::{GameTestContext, GameTestResult};
use pumpkin_util::{GameMode, math::position::BlockPos, math::vector3::Vector3};

const ORIGIN: BlockPos = BlockPos(Vector3::new(1, 1, 1));

/// Pumpkin-MC/Pumpkin#4734: water flows seven blocks from a source on flat ground.
pub(super) async fn test_water_spreads_seven_blocks(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(14, 4, 5).await?;
    test.build_floor(14, 5, &Block::STONE).await?;
    test.set_block_default(&BlockPos::new(1, 1, 2), &Block::WATER)
        .await?;
    test.start_sequence()
        .then_idle(80)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(8, 1, 2), &Block::WATER)
                .await?;
            test.assert_block_not_present(&BlockPos::new(9, 1, 2), &Block::WATER)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4673: soul sand below water makes an upward bubble column.
pub(super) async fn test_soul_sand_makes_bubble_column(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 6, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    for (x, z) in [(1, 2), (3, 2), (2, 1), (2, 3)] {
        for y in 1..=4 {
            test.set_block_default(&BlockPos::new(x, y, z), &Block::STONE)
                .await?;
        }
    }
    for y in 2..=4 {
        test.execute_command(&BlockPos::new(2, y, 2), "setblock ~ ~ ~ minecraft:water")
            .await?;
    }
    test.execute_command(
        &BlockPos::new(2, 1, 2),
        "setblock ~ ~ ~ minecraft:soul_sand",
    )
    .await?;
    test.start_sequence()
        .then_idle(40)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(2, 2, 2), &Block::BUBBLE_COLUMN)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4355: a negative `/xp add` clamps the level to 0.
pub(super) async fn test_xp_add_negative_levels_clamps_to_zero(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(3, 3, 3).await?;
    test.build_floor(3, 3, &Block::STONE).await?;
    let player = test
        .spawn_simulated_player("XpPlayer", Vector3::new(1.5, 1.0, 1.5), GameMode::Survival)
        .await?;
    let name = player.name().to_string();
    test.execute_command(&ORIGIN, &format!("experience set {name} 24 levels"))
        .await?;
    test.execute_command(&ORIGIN, &format!("experience add {name} -100 levels"))
        .await?;
    let levels = test
        .execute_command(&ORIGIN, &format!("experience query {name} levels"))
        .await?;
    test.assert_true(levels == 0, "the level is clamped to 0")?;
    test.succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4360: `data modify ... insert <index> value` inserts at the index.
pub(super) async fn test_data_modify_insert_with_index(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(3, 3, 3).await?;
    test.execute_command(&ORIGIN, "data merge storage gametest:insert {a:[1,2,3]}")
        .await?;
    test.execute_command(
        &ORIGIN,
        "data modify storage gametest:insert a insert 1 value 9",
    )
    .await?;
    let inserted = test
        .execute_command(&ORIGIN, "data get storage gametest:insert a[1]")
        .await?;
    test.assert_true(inserted == 9, "the value is inserted at index 1")?;
    test.succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4719: `execute if items` matches the items of a container slot.
pub(super) async fn test_execute_if_items(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(3, 3, 3).await?;
    test.build_floor(3, 3, &Block::STONE).await?;
    test.set_block_default(&ORIGIN, &Block::CHEST).await?;
    test.set_container_item(&ORIGIN, 0, "minecraft:stick", 1)
        .await?;
    test.execute_command(
        &ORIGIN,
        "execute if items block ~ ~ ~ container.0 minecraft:stick",
    )
    .await?;
    test.execute_command(
        &ORIGIN,
        "execute unless items block ~ ~ ~ container.0 minecraft:diamond",
    )
    .await?;
    test.succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4718: entity selectors accept `type=#tag` and `type=!#tag`.
pub(super) async fn test_selector_type_tag(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 4, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    test.spawn_entity("minecraft:zombie", Vector3::new(1.5, 1.0, 1.5))
        .await?
        .set_no_ai(true)?;
    test.spawn_entity("minecraft:pig", Vector3::new(3.5, 1.0, 3.5))
        .await?
        .set_no_ai(true)?;
    test.start_sequence()
        .then_idle(2)
        .then_execute(|test| async move {
            test.execute_command(
                &ORIGIN,
                "execute if entity @e[type=#minecraft:zombies,distance=..8]",
            )
            .await?;
            test.execute_command(
                &ORIGIN,
                "execute if entity @e[type=!#minecraft:zombies,type=minecraft:pig,distance=..8]",
            )
            .await
            .map(|_| ())
        })
        .then_succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4677: a chest with a loot table drops its loot when broken unopened.
pub(super) async fn test_unopened_loot_chest_drops_loot(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 4, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    test.execute_command(
        &ORIGIN,
        "setblock ~ ~ ~ minecraft:chest{LootTable:\"minecraft:chests/nether_bridge\"}",
    )
    .await?;
    test.execute_command(&ORIGIN, "setblock ~ ~ ~ minecraft:air destroy")
        .await?;
    test.start_sequence()
        .then_idle(3)
        .then_execute(|test| async move {
            test.execute_command(
                &ORIGIN,
                "execute if entity @e[type=minecraft:item,distance=..4]",
            )
            .await
            .map(|_| ())
        })
        .then_succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4678: a sculk sensor reacts to an entity landing within its range.
pub(super) async fn test_sculk_sensor_detects_lever(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(8, 4, 5).await?;
    test.build_floor(8, 5, &Block::STONE).await?;
    test.set_block_default(&BlockPos::new(1, 1, 2), &Block::SCULK_SENSOR)
        .await?;
    test.set_block_default(&BlockPos::new(5, 1, 2), &Block::LEVER)
        .await?;
    test.start_sequence()
        .then_idle(5)
        .then_execute(|test| async move { test.pull_lever(&BlockPos::new(5, 1, 2)).await })
        // The vibration travels one block a tick.
        .then_idle(8)
        .then_execute(|test| async move {
            test.execute_command(
                &BlockPos::new(1, 1, 2),
                "execute if block ~ ~ ~ minecraft:sculk_sensor[sculk_sensor_phase=active]",
            )
            .await
            .map(|_| ())
        })
        .then_succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4386: a boat floating in lava burns up.
pub(super) async fn test_lava_destroys_boat(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 4, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    for (x, z) in [(1, 2), (3, 2), (2, 1), (2, 3)] {
        test.set_block_default(&BlockPos::new(x, 1, z), &Block::STONE)
            .await?;
    }
    test.set_block_default(&BlockPos::new(2, 1, 2), &Block::LAVA)
        .await?;
    test.spawn_entity("minecraft:oak_boat", Vector3::new(2.5, 1.0, 2.5))
        .await?;
    test.start_sequence()
        .then_wait_until(|test| async move {
            test.assert_entity_not_present("minecraft:oak_boat").await
        })
        .then_succeed();
    Ok(())
}
