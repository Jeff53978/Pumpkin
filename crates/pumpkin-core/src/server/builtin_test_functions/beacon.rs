use pumpkin_data::Block;
use pumpkin_gametest::{GameTestContext, GameTestResult};
use pumpkin_util::math::position::BlockPos;

/// A beacon on a one layer pyramid has level 1 and holds a payment item.
pub(super) async fn test_beacon_counts_its_pyramid_and_holds_payment(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(3, 4, 3).await?;
    test.build_floor(3, 3, &Block::IRON_BLOCK).await?;

    let beacon_pos = BlockPos::new(1, 1, 1);
    test.set_block_default(&beacon_pos, &Block::BEACON).await?;
    test.set_container_item(&beacon_pos, 0, "minecraft:iron_ingot", 1)
        .await?;

    test.start_sequence()
        .then_idle(85)
        .then_execute(move |test| async move {
            test.assert_container_contains_count(&beacon_pos, "minecraft:iron_ingot", 1)
                .await?;
            let level_one = test
                .execute_command(&beacon_pos, "execute if data block ~ ~ ~ {Levels:1}")
                .await?;
            test.assert_true(level_one == 1, "beacon should count a one layer pyramid")
        })
        .then_succeed();
    Ok(())
}

/// A solid block above the beacon blocks the beam, so the base is not counted as a working pyramid.
pub(super) async fn test_beacon_beam_blocked_by_stone(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(3, 4, 3).await?;
    test.build_floor(3, 3, &Block::IRON_BLOCK).await?;

    let beacon_pos = BlockPos::new(1, 1, 1);
    test.set_block_default(&beacon_pos, &Block::BEACON).await?;
    test.set_block_default(&BlockPos::new(1, 3, 1), &Block::STONE)
        .await?;

    test.start_sequence()
        .then_idle(85)
        .then_execute(move |test| async move {
            let level_one = test
                .execute_command(&beacon_pos, "execute if data block ~ ~ ~ {Levels:1}")
                .await?;
            test.assert_true(level_one == 0, "a blocked beam should not give effects")
        })
        .then_succeed();
    Ok(())
}
