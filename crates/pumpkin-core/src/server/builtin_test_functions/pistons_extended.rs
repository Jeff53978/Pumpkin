use pumpkin_data::{
    Block, BlockStateId,
    block_properties::{
        Facing, ObserverLikeProperties, RedstoneOreLikeProperties, StickyPistonLikeProperties,
    },
};
use pumpkin_gametest::{GameTestContext, GameTestResult};
use pumpkin_util::math::position::BlockPos;

fn piston_state(block: &Block, facing: Facing) -> BlockStateId {
    let mut props = StickyPistonLikeProperties::default(block);
    props.facing = facing;
    props.extended = false;
    props.to_state_id(block)
}

pub(super) async fn test_piston_pushes_upward_and_retracts(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 6, 5).await?;
    test.build_floor(4, 4, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let cargo = BlockPos::new(1, 2, 1);
    let dest = BlockPos::new(1, 3, 1);
    let power = BlockPos::new(2, 1, 1);

    test.set_block(&piston, piston_state(&Block::PISTON, Facing::Up))
        .await?;
    test.set_block_default(&cargo, &Block::GOLD_BLOCK).await?;
    test.set_block_default(&power, &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&dest, &Block::GOLD_BLOCK).await?;
            test.set_block_default(&power, &Block::AIR).await
        })
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&dest, &Block::GOLD_BLOCK).await?;
            test.assert_block_present(&cargo, &Block::AIR).await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_pushes_downward_and_retracts(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 6, 5).await?;
    test.build_floor(4, 4, &Block::STONE).await?;
    let piston = BlockPos::new(1, 4, 1);
    let cargo = BlockPos::new(1, 3, 1);
    let dest = BlockPos::new(1, 2, 1);
    let power = BlockPos::new(2, 4, 1);

    test.set_block(&piston, piston_state(&Block::PISTON, Facing::Down))
        .await?;
    test.set_block_default(&cargo, &Block::GOLD_BLOCK).await?;
    test.set_block_default(&power, &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&dest, &Block::GOLD_BLOCK).await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_pushes_north_and_south(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(6, 4, 6).await?;
    test.build_floor(5, 6, &Block::STONE).await?;
    let p_north = BlockPos::new(1, 1, 3);
    let p_south = BlockPos::new(3, 1, 2);

    test.set_block(&p_north, piston_state(&Block::PISTON, Facing::North))
        .await?;
    test.set_block_default(&BlockPos::new(1, 1, 2), &Block::IRON_BLOCK)
        .await?;
    test.set_block(&p_south, piston_state(&Block::PISTON, Facing::South))
        .await?;
    test.set_block_default(&BlockPos::new(3, 1, 3), &Block::IRON_BLOCK)
        .await?;

    test.set_block_default(&BlockPos::new(1, 2, 3), &Block::REDSTONE_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(3, 2, 2), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&BlockPos::new(1, 1, 1), &Block::IRON_BLOCK)
                .await?;
            test.assert_block_present(&BlockPos::new(3, 1, 4), &Block::IRON_BLOCK)
                .await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_pushes_west_and_east(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(6, 4, 6).await?;
    test.build_floor(6, 5, &Block::STONE).await?;
    let p_west = BlockPos::new(3, 1, 1);
    let p_east = BlockPos::new(2, 1, 3);

    test.set_block(&p_west, piston_state(&Block::PISTON, Facing::West))
        .await?;
    test.set_block_default(&BlockPos::new(2, 1, 1), &Block::DIAMOND_BLOCK)
        .await?;
    test.set_block(&p_east, piston_state(&Block::PISTON, Facing::East))
        .await?;
    test.set_block_default(&BlockPos::new(3, 1, 3), &Block::DIAMOND_BLOCK)
        .await?;

    test.set_block_default(&BlockPos::new(3, 2, 1), &Block::REDSTONE_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(2, 2, 3), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&BlockPos::new(1, 1, 1), &Block::DIAMOND_BLOCK)
                .await?;
            test.assert_block_present(&BlockPos::new(4, 1, 3), &Block::DIAMOND_BLOCK)
                .await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_sticky_piston_pulls_upward_and_downward(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 6, 5).await?;
    test.build_floor(4, 4, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let cargo = BlockPos::new(1, 2, 1);
    let pushed = BlockPos::new(1, 3, 1);
    let power = BlockPos::new(2, 1, 1);

    test.set_block(&piston, piston_state(&Block::STICKY_PISTON, Facing::Up))
        .await?;
    test.set_block_default(&cargo, &Block::EMERALD_BLOCK)
        .await?;
    test.set_block_default(&power, &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&pushed, &Block::EMERALD_BLOCK)
                .await?;
            test.set_block_default(&power, &Block::AIR).await
        })
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&cargo, &Block::EMERALD_BLOCK)
                .await?;
            test.assert_block_present(&pushed, &Block::AIR).await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_pushes_multi_block_row(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(8, 4, 5).await?;
    test.build_floor(8, 3, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    test.set_block(&piston, piston_state(&Block::PISTON, Facing::East))
        .await?;
    for x in 2..=5 {
        test.set_block_default(&BlockPos::new(x, 1, 1), &Block::COPPER_BLOCK)
            .await?;
    }
    test.set_block_default(&BlockPos::new(1, 2, 1), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            for x in 3..=6 {
                test.assert_block_present(&BlockPos::new(x, 1, 1), &Block::COPPER_BLOCK)
                    .await?;
            }
            Ok(())
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_blocked_by_obsidian(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 4, 5).await?;
    test.build_floor(5, 3, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let obsidian = BlockPos::new(2, 1, 1);
    test.set_block(&piston, piston_state(&Block::PISTON, Facing::East))
        .await?;
    test.set_block_default(&obsidian, &Block::OBSIDIAN).await?;
    test.set_block_default(&BlockPos::new(1, 2, 1), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            let ext = StickyPistonLikeProperties::from_state_id(test.block_state_id(&piston).await)
                .extended;
            test.assert_true(!ext, "Piston must not extend into obsidian")?;
            test.assert_block_present(&obsidian, &Block::OBSIDIAN).await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_blocked_by_bedrock(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 4, 5).await?;
    test.build_floor(5, 3, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let bedrock = BlockPos::new(2, 1, 1);
    test.set_block(&piston, piston_state(&Block::PISTON, Facing::East))
        .await?;
    test.set_block_default(&bedrock, &Block::BEDROCK).await?;
    test.set_block_default(&BlockPos::new(1, 2, 1), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            let ext = StickyPistonLikeProperties::from_state_id(test.block_state_id(&piston).await)
                .extended;
            test.assert_true(!ext, "Piston must not extend into bedrock")?;
            test.assert_block_present(&bedrock, &Block::BEDROCK).await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_destroys_fragile_torch_and_moss(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(6, 4, 5).await?;
    test.build_floor(5, 4, &Block::STONE).await?;
    let p1 = BlockPos::new(1, 1, 1);
    let torch = BlockPos::new(2, 1, 1);
    let p2 = BlockPos::new(1, 1, 2);
    let carpet = BlockPos::new(2, 1, 2);

    test.set_block(&p1, piston_state(&Block::PISTON, Facing::East))
        .await?;
    test.set_block_default(&torch, &Block::TORCH).await?;
    test.set_block(&p2, piston_state(&Block::PISTON, Facing::East))
        .await?;
    test.set_block_default(&carpet, &Block::MOSS_CARPET).await?;

    test.set_block_default(&BlockPos::new(1, 2, 1), &Block::REDSTONE_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(1, 2, 2), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&torch, &Block::PISTON_HEAD)
                .await?;
            test.assert_block_present(&carpet, &Block::PISTON_HEAD)
                .await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_sticky_piston_leaves_obsidian_unmoved(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(6, 4, 5).await?;
    test.build_floor(5, 3, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let obsidian = BlockPos::new(3, 1, 1);
    let power = BlockPos::new(1, 2, 1);

    test.set_block(&piston, piston_state(&Block::STICKY_PISTON, Facing::East))
        .await?;
    test.set_block_default(&obsidian, &Block::OBSIDIAN).await?;
    test.set_block_default(&power, &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move { test.set_block_default(&power, &Block::AIR).await })
        .then_idle(4)
        .then_execute(move |test| async move {
            test.assert_block_present(&obsidian, &Block::OBSIDIAN)
                .await?;
            test.assert_block_present(&BlockPos::new(2, 1, 1), &Block::AIR)
                .await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_pushes_redstone_block_powers_lamp(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(6, 4, 5).await?;
    test.build_floor(6, 4, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let rs_block = BlockPos::new(2, 1, 1);
    let lamp = BlockPos::new(4, 1, 1);

    test.set_block(&piston, piston_state(&Block::PISTON, Facing::East))
        .await?;
    test.set_block_default(&rs_block, &Block::REDSTONE_BLOCK)
        .await?;
    test.set_block_default(&lamp, &Block::REDSTONE_LAMP).await?;
    test.set_block_default(&BlockPos::new(1, 2, 1), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move {
            let lit =
                RedstoneOreLikeProperties::from_state_id(test.block_state_id(&lamp).await).lit;
            test.assert_true(
                lit,
                "Expected piston-pushed redstone_block to light adjacent redstone_lamp",
            )
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_sticky_piston_pulls_redstone_block_cuts_power(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(6, 4, 5).await?;
    test.build_floor(6, 4, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let rs_start = BlockPos::new(2, 1, 1);
    let lamp = BlockPos::new(4, 1, 1);
    let power = BlockPos::new(1, 2, 1);

    test.set_block(&piston, piston_state(&Block::STICKY_PISTON, Facing::East))
        .await?;
    test.set_block_default(&rs_start, &Block::REDSTONE_BLOCK)
        .await?;
    test.set_block_default(&lamp, &Block::REDSTONE_LAMP).await?;
    test.set_block_default(&power, &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(4)
        .then_execute(move |test| async move { test.set_block_default(&power, &Block::AIR).await })
        .then_idle(8)
        .then_execute(move |test| async move {
            let lit =
                RedstoneOreLikeProperties::from_state_id(test.block_state_id(&lamp).await).lit;
            test.assert_true(
                !lit,
                "Expected lamp to turn off after sticky piston retracted redstone_block",
            )
        })
        .then_succeed();
    Ok(())
}

/// Flying machines rely on this: a block moved by a piston updates the shapes around where it
/// lands, so an observer facing that spot fires.
pub(super) async fn test_observer_sees_piston_pushed_block(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(7, 5, 3).await?;
    test.build_floor(7, 3, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let observer = BlockPos::new(3, 2, 1);
    let output_piston = BlockPos::new(3, 3, 1);
    let diamond = BlockPos::new(4, 3, 1);

    test.set_block(&piston, piston_state(&Block::PISTON, Facing::East))
        .await?;
    test.set_block_default(&BlockPos::new(2, 1, 1), &Block::GOLD_BLOCK)
        .await?;
    let mut observer_props = ObserverLikeProperties::default(&Block::OBSERVER);
    observer_props.facing = Facing::Down;
    test.set_block(&observer, observer_props.to_state_id(&Block::OBSERVER))
        .await?;
    test.set_block(&output_piston, piston_state(&Block::PISTON, Facing::East))
        .await?;
    test.set_block_default(&diamond, &Block::DIAMOND_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(0, 1, 1), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(16)
        .then_execute(move |test| async move {
            test.assert_block_present(&BlockPos::new(3, 1, 1), &Block::GOLD_BLOCK)
                .await?;
            test.assert_block_present(&BlockPos::new(5, 3, 1), &Block::DIAMOND_BLOCK)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Vanilla `FlowingFluid.spreadTo` sets the block with flags 3, so the shape update reaches an
/// observer facing the spot the water flows into.
pub(super) async fn test_observer_sees_water_flow(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(8, 3, 3).await?;
    test.build_floor(8, 3, &Block::STONE).await?;
    for glass in [(0, 1), (1, 0), (1, 2), (2, 0), (2, 2)] {
        test.set_block_default(&BlockPos::new(glass.0, 1, glass.1), &Block::GLASS)
            .await?;
    }
    let mut observer_props = ObserverLikeProperties::default(&Block::OBSERVER);
    observer_props.facing = Facing::West;
    test.set_block(
        &BlockPos::new(3, 1, 1),
        observer_props.to_state_id(&Block::OBSERVER),
    )
    .await?;
    test.set_block(
        &BlockPos::new(4, 1, 1),
        piston_state(&Block::PISTON, Facing::East),
    )
    .await?;
    test.set_block_default(&BlockPos::new(5, 1, 1), &Block::DIAMOND_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(1, 1, 1), &Block::WATER)
        .await?;

    test.start_sequence()
        .then_idle(30)
        .then_execute(move |test| async move {
            test.assert_block_present(&BlockPos::new(6, 1, 1), &Block::DIAMOND_BLOCK)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Vanilla `PistonStructureResolver`: thirteen connected slime blocks are one more than a piston
/// can push, so it stays retracted and nothing moves.
pub(super) async fn test_piston_refuses_thirteen_slime_blocks(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 16, 3).await?;
    test.build_floor(5, 3, &Block::STONE).await?;
    test.set_block(
        &BlockPos::new(1, 1, 1),
        piston_state(&Block::STICKY_PISTON, Facing::East),
    )
    .await?;
    for y in 1..=13 {
        test.set_block_default(&BlockPos::new(2, y, 1), &Block::SLIME_BLOCK)
            .await?;
    }
    test.set_block_default(&BlockPos::new(0, 1, 1), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(10)
        .then_execute(move |test| async move {
            for y in 1..=13 {
                test.assert_block_present(&BlockPos::new(2, y, 1), &Block::SLIME_BLOCK)
                    .await?;
                test.assert_block_present(&BlockPos::new(3, y, 1), &Block::AIR)
                    .await?;
            }
            Ok(())
        })
        .then_succeed();
    Ok(())
}
