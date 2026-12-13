use std::sync::atomic::Ordering::Relaxed;

use pumpkin_data::{
    Block,
    block_properties::{Facing, StickyPistonLikeProperties},
    entity::EntityType,
};
use pumpkin_gametest::{GameTestContext, GameTestError, GameTestResult};
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};

use crate::{
    entity::{Entity, mob::spawn::EntitySpawnReason, r#type::check_spawn_rules},
    server::server_test_manager::server_world,
};

/// A sticky piston pulls a glass pane back on every slow pulse, like vanilla.
pub(super) async fn test_sticky_piston_pane_pulses(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 6, 5).await?;
    test.build_floor(4, 4, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let pane = BlockPos::new(1, 2, 1);
    let pushed = BlockPos::new(1, 3, 1);
    let power = BlockPos::new(2, 1, 1);

    let mut props = StickyPistonLikeProperties::default(&Block::STICKY_PISTON);
    props.facing = Facing::Up;
    props.extended = false;
    test.set_block(&piston, props.to_state_id(&Block::STICKY_PISTON))
        .await?;
    test.set_block_default(&pane, &Block::GLASS_PANE).await?;

    let mut sequence = test.start_sequence();
    for _ in 0..3 {
        sequence = sequence
            .then_execute(move |test| async move {
                test.set_block_default(&power, &Block::REDSTONE_BLOCK).await
            })
            .then_idle(10)
            .then_execute(move |test| async move {
                test.assert_block_present(&pushed, &Block::GLASS_PANE)
                    .await?;
                test.set_block_default(&power, &Block::AIR).await
            })
            .then_idle(10)
            .then_execute(move |test| async move {
                test.assert_block_present(&pane, &Block::GLASS_PANE).await?;
                test.assert_block_present(&pushed, &Block::AIR).await
            });
    }
    sequence.then_succeed();
    Ok(())
}

/// `Squid.checkSquidSpawnRules` needs water above the spawn position, so one layer never works.
pub(super) async fn test_squid_needs_two_water_layers(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    let world = server_world(&test)?;
    let sea_level = world.sea_level;

    let low = BlockPos::new(1, 1, 1);
    let high = BlockPos::new(3, 1, 3);
    test.set_block_default(&low, &Block::WATER).await?;
    test.set_block_default(&high, &Block::WATER).await?;
    test.set_block_default(&high.up(), &Block::WATER).await?;

    let squid = &EntityType::SQUID;
    let spawn = |pos: &BlockPos| {
        check_spawn_rules(
            squid,
            world.as_ref(),
            &test.absolute_pos(pos),
            false,
            EntitySpawnReason::Natural,
        )
    };
    test.assert_false(spawn(&low), "squid spawned in a single layer of water")?;

    let y = test.absolute_pos(&high).0.y;
    let in_range = y >= sea_level - 13 && y <= sea_level;
    test.assert_true(
        spawn(&high) == in_range,
        "squid spawn height must be between sea level - 13 and sea level",
    )?;
    test.succeed();
    Ok(())
}

fn sticky_piston_state(facing: Facing) -> pumpkin_data::BlockStateId {
    let mut props = StickyPistonLikeProperties::default(&Block::STICKY_PISTON);
    props.facing = facing;
    props.extended = false;
    props.to_state_id(&Block::STICKY_PISTON)
}

fn piston_state(facing: Facing) -> pumpkin_data::BlockStateId {
    let mut props = StickyPistonLikeProperties::default(&Block::PISTON);
    props.facing = facing;
    props.extended = false;
    props.to_state_id(&Block::PISTON)
}

/// Lays a row of `count` blocks east of an east-facing piston at x = 1 and powers the piston.
async fn east_row_setup(test: &GameTestContext, count: i32, block: &Block) -> GameTestResult<()> {
    test.set_dimensions(count + 6, 4, 5).await?;
    test.build_floor(count + 6, 5, &Block::STONE).await?;
    test.set_block(&BlockPos::new(1, 1, 2), piston_state(Facing::East))
        .await?;
    for x in 0..count {
        test.set_block_default(&BlockPos::new(2 + x, 1, 2), block)
            .await?;
    }
    test.set_block_default(&BlockPos::new(1, 2, 2), &Block::REDSTONE_BLOCK)
        .await
}

/// `PistonStructureResolver.MAX_PUSH_DEPTH` is 12, so twelve blocks move.
pub(super) async fn test_piston_pushes_twelve_blocks(test: GameTestContext) -> GameTestResult<()> {
    east_row_setup(&test, 12, &Block::COPPER_BLOCK).await?;
    test.start_sequence()
        .then_idle(6)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(3, 1, 2), &Block::COPPER_BLOCK)
                .await?;
            test.assert_block_present(&BlockPos::new(14, 1, 2), &Block::COPPER_BLOCK)
                .await
        })
        .then_succeed();
    Ok(())
}

/// A thirteenth block makes the whole push fail.
pub(super) async fn test_piston_cannot_push_thirteen_blocks(
    test: GameTestContext,
) -> GameTestResult<()> {
    east_row_setup(&test, 13, &Block::COPPER_BLOCK).await?;
    test.start_sequence()
        .then_idle(8)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(2, 1, 2), &Block::COPPER_BLOCK)
                .await?;
            test.assert_block_present(&BlockPos::new(14, 1, 2), &Block::COPPER_BLOCK)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Blocks with a block entity are never pushed.
pub(super) async fn test_piston_cannot_push_chest(test: GameTestContext) -> GameTestResult<()> {
    east_row_setup(&test, 1, &Block::CHEST).await?;
    test.start_sequence()
        .then_idle(8)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(2, 1, 2), &Block::CHEST)
                .await?;
            test.assert_block_not_present(&BlockPos::new(3, 1, 2), &Block::CHEST)
                .await
        })
        .then_succeed();
    Ok(())
}

pub(super) async fn test_piston_cannot_push_furnace(test: GameTestContext) -> GameTestResult<()> {
    east_row_setup(&test, 1, &Block::FURNACE).await?;
    test.start_sequence()
        .then_idle(8)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(2, 1, 2), &Block::FURNACE)
                .await
        })
        .then_succeed();
    Ok(())
}

/// A sticky piston pulls a slime block together with the blocks stuck to its side.
pub(super) async fn test_sticky_piston_pulls_slime_with_attached_block(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(6, 6, 5).await?;
    test.build_floor(6, 5, &Block::STONE).await?;
    test.set_block(&BlockPos::new(1, 1, 2), sticky_piston_state(Facing::Up))
        .await?;
    test.set_block_default(&BlockPos::new(1, 2, 2), &Block::SLIME_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(2, 2, 2), &Block::GOLD_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(0, 1, 2), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(6)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(1, 3, 2), &Block::SLIME_BLOCK)
                .await?;
            test.assert_block_present(&BlockPos::new(2, 3, 2), &Block::GOLD_BLOCK)
                .await?;
            test.set_block_default(&BlockPos::new(0, 1, 2), &Block::AIR)
                .await
        })
        .then_idle(8)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(1, 2, 2), &Block::SLIME_BLOCK)
                .await?;
            test.assert_block_present(&BlockPos::new(2, 2, 2), &Block::GOLD_BLOCK)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Glazed terracotta has `PUSH_ONLY`: a piston pushes it, a sticky piston does not pull it back.
pub(super) async fn test_sticky_piston_leaves_glazed_terracotta(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 6, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    test.set_block(&BlockPos::new(1, 1, 2), sticky_piston_state(Facing::Up))
        .await?;
    test.set_block_default(&BlockPos::new(1, 2, 2), &Block::WHITE_GLAZED_TERRACOTTA)
        .await?;
    test.set_block_default(&BlockPos::new(0, 1, 2), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(6)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(1, 3, 2), &Block::WHITE_GLAZED_TERRACOTTA)
                .await?;
            test.set_block_default(&BlockPos::new(0, 1, 2), &Block::AIR)
                .await
        })
        .then_idle(8)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(1, 3, 2), &Block::WHITE_GLAZED_TERRACOTTA)
                .await?;
            test.assert_block_present(&BlockPos::new(1, 2, 2), &Block::AIR)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Every world made through `create_world` has its own nether, so a portal never reaches the
/// survival nether from another world.
pub(super) async fn test_portals_link_to_their_own_nether(
    test: GameTestContext,
) -> GameTestResult<()> {
    use pumpkin_data::dimension::Dimension;

    test.set_dimensions(3, 3, 3).await?;
    let world = server_world(&test)?;
    let server = world
        .server
        .upgrade()
        .ok_or_else(|| test.fail("server is gone"))?;

    let lobby = server.create_world("gametest_lobby".to_string(), Dimension::OVERWORLD);
    let lobby_nether = server.get_linked_world(&lobby, &Dimension::THE_NETHER);
    test.assert_true(
        lobby_nether.get_world_name() == "gametest_lobby_nether",
        "lobby nether has its own world",
    )?;
    test.assert_true(
        lobby_nether.dimension.minecraft_name == Dimension::THE_NETHER.minecraft_name,
        "lobby nether is a nether",
    )?;
    test.assert_true(
        !std::sync::Arc::ptr_eq(
            &lobby_nether,
            &server.get_world_from_dimension(&Dimension::THE_NETHER),
        ),
        "lobby nether is not the survival nether",
    )?;
    let back = server.get_linked_world(&lobby_nether, &Dimension::OVERWORLD);
    test.assert_true(
        std::sync::Arc::ptr_eq(&back, &lobby),
        "the nether portal leads back to the lobby",
    )?;
    let survival_nether = server.get_linked_world(&world, &Dimension::THE_NETHER);
    test.assert_true(
        std::sync::Arc::ptr_eq(
            &survival_nether,
            &server.get_world_from_dimension(&Dimension::THE_NETHER),
        ),
        "the main overworld keeps the default nether",
    )?;
    test.succeed();
    Ok(())
}

/// Leaves broken without a tool drop sticks with the vanilla chance of 2%.
pub(super) async fn test_leaves_drop_sticks_without_tool(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(12, 12, 12).await?;
    test.build_floor(12, 12, &Block::STONE).await?;
    for x in 0..10 {
        for y in 1..11 {
            for z in 0..10 {
                test.execute_command(
                    &BlockPos::new(x, y, z),
                    "setblock ~ ~ ~ minecraft:oak_leaves[persistent=false]",
                )
                .await?;
            }
        }
    }
    test.start_sequence()
        .then_idle(2)
        .then_execute(|test| async move {
            for x in 0..10 {
                for y in 1..11 {
                    for z in 0..10 {
                        test.execute_command(
                            &BlockPos::new(x, y, z),
                            "setblock ~ ~ ~ minecraft:air destroy",
                        )
                        .await?;
                    }
                }
            }
            Ok(())
        })
        .then_idle(4)
        .then_execute(|test| async move {
            let mut sticks = 0;
            for expected in 1..=80 {
                // 1000 leaves at 2% average 20 sticks, 1.5 per drop; any count from 5 to 80 fits.
                if test
                    .assert_item_entity_count(
                        "minecraft:stick",
                        &BlockPos::new(5, 5, 5),
                        12.0,
                        expected,
                    )
                    .await
                    .is_ok()
                {
                    sticks = expected;
                    break;
                }
            }
            test.assert_true(
                (5..=80).contains(&sticks),
                format!("found {sticks} sticks from 1000 leaves"),
            )
        })
        .then_succeed();
    Ok(())
}

/// A pulse that outlasts the push (the pane settles two ticks after the block event) pulls the
/// pane back, whatever its length, like vanilla's `PistonBaseBlock.checkIfExtend`.
pub(super) async fn test_sticky_piston_pane_pulse_lengths(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 6, 5).await?;
    test.build_floor(4, 4, &Block::STONE).await?;
    let piston = BlockPos::new(1, 1, 1);
    let pane = BlockPos::new(1, 2, 1);
    let pushed = BlockPos::new(1, 3, 1);
    let power = BlockPos::new(2, 1, 1);

    test.set_block(&piston, sticky_piston_state(Facing::Up))
        .await?;
    test.set_block_default(&pane, &Block::GLASS_PANE).await?;

    let mut sequence = test.start_sequence();
    for length in [5u32, 6, 8, 12] {
        sequence = sequence
            .then_execute(move |test| async move {
                test.set_block_default(&power, &Block::REDSTONE_BLOCK).await
            })
            .then_idle(length)
            .then_execute(
                move |test| async move { test.set_block_default(&power, &Block::AIR).await },
            )
            .then_idle(10)
            .then_execute(move |test| async move {
                test.assert_block_present(&pane, &Block::GLASS_PANE).await?;
                test.assert_block_present(&pushed, &Block::AIR).await
            });
    }
    sequence.then_succeed();
    Ok(())
}

/// Slime and honey do not stick to each other, so a sticky piston pulling slime leaves honey.
pub(super) async fn test_slime_does_not_drag_honey(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(6, 6, 5).await?;
    test.build_floor(6, 5, &Block::STONE).await?;
    test.set_block(&BlockPos::new(1, 1, 2), sticky_piston_state(Facing::Up))
        .await?;
    test.set_block_default(&BlockPos::new(1, 2, 2), &Block::SLIME_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(2, 2, 2), &Block::HONEY_BLOCK)
        .await?;
    test.set_block_default(&BlockPos::new(0, 1, 2), &Block::REDSTONE_BLOCK)
        .await?;

    test.start_sequence()
        .then_idle(6)
        .then_execute(|test| async move {
            test.assert_block_present(&BlockPos::new(1, 3, 2), &Block::SLIME_BLOCK)
                .await?;
            test.assert_block_present(&BlockPos::new(2, 2, 2), &Block::HONEY_BLOCK)
                .await
        })
        .then_succeed();
    Ok(())
}

/// A piston destroys blocks with `PushReaction.DESTROY` instead of pushing them.
pub(super) async fn test_piston_destroys_dandelion(test: GameTestContext) -> GameTestResult<()> {
    east_row_setup(&test, 1, &Block::DANDELION).await?;
    test.start_sequence()
        .then_idle(6)
        .then_execute(|test| async move {
            test.assert_block_not_present(&BlockPos::new(3, 1, 2), &Block::DANDELION)
                .await?;
            test.assert_block_present(&BlockPos::new(2, 1, 2), &Block::PISTON_HEAD)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Oak leaves broken without a tool drop saplings with the vanilla chance of 5%.
pub(super) async fn test_leaves_drop_saplings_without_tool(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(12, 12, 12).await?;
    test.build_floor(12, 12, &Block::STONE).await?;
    for x in 0..10 {
        for y in 1..11 {
            for z in 0..10 {
                test.execute_command(
                    &BlockPos::new(x, y, z),
                    "setblock ~ ~ ~ minecraft:oak_leaves[persistent=false]",
                )
                .await?;
            }
        }
    }
    test.start_sequence()
        .then_idle(2)
        .then_execute(|test| async move {
            for x in 0..10 {
                for y in 1..11 {
                    for z in 0..10 {
                        test.execute_command(
                            &BlockPos::new(x, y, z),
                            "setblock ~ ~ ~ minecraft:air destroy",
                        )
                        .await?;
                    }
                }
            }
            Ok(())
        })
        .then_idle(4)
        .then_execute(|test| async move {
            let mut saplings = 0;
            for expected in 1..=200 {
                // 1000 leaves at 5% average 50 saplings.
                if test
                    .assert_item_entity_count(
                        "minecraft:oak_sapling",
                        &BlockPos::new(5, 5, 5),
                        12.0,
                        expected,
                    )
                    .await
                    .is_ok()
                {
                    saplings = expected;
                    break;
                }
            }
            test.assert_true(
                (15..=120).contains(&saplings),
                format!("found {saplings} saplings from 1000 leaves"),
            )
        })
        .then_succeed();
    Ok(())
}

/// `Mob.isSunBurnTick` reads the sky light of the block holding the eyes, so one block overhead is
/// enough shade even when every neighbouring column is open.
pub(super) async fn test_single_block_roof_stops_sun_burn(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(9, 5, 5).await?;
    test.build_floor(9, 5, &Block::STONE).await?;
    test.set_block_default(&BlockPos::new(2, 3, 2), &Block::STONE)
        .await?;
    test.run_after_delay(20, |test| async move {
        let world = server_world(&test)?;
        let mut zombies = Vec::new();
        for x in [2.5, 6.5] {
            let handle = test
                .spawn_entity("minecraft:zombie", Vector3::new(x, 1.0, 2.5))
                .await?;
            handle.set_no_ai(true)?;
            zombies.push(
                world
                    .get_entity_by_id(handle.entity_id())
                    .ok_or_else(|| GameTestError::World("Spawned zombie is missing".to_string()))?,
            );
        }
        test.start_sequence()
            .then_idle(300)
            .then_execute(move |test| {
                let burning =
                    |index: usize| zombies[index].get_entity().fire_ticks.load(Relaxed) > 0;
                let (roofed, open) = (burning(0), burning(1));
                async move {
                    test.assert_false(roofed, "the zombie under the roof burned")?;
                    test.assert_true(open, "the zombie in the open did not burn")
                }
            })
            .then_succeed();
        Ok(())
    });
    Ok(())
}

/// Signs are only `ignitedByLava`: fire next to one without support goes out at once and the sign
/// never burns.
pub(super) async fn test_fire_cannot_hang_on_a_sign(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    let sign = BlockPos::new(2, 2, 2);
    let beside = BlockPos::new(3, 2, 2);
    let plank_fire = BlockPos::new(2, 2, 3);
    test.set_block_default(&BlockPos::new(2, 1, 2), &Block::STONE)
        .await?;
    test.set_block_default(&sign, &Block::OAK_SIGN).await?;
    test.set_block_default(&beside, &Block::FIRE).await?;
    test.assert_block_present(&beside, &Block::AIR).await?;

    test.set_block_default(&BlockPos::new(2, 2, 4), &Block::OAK_PLANKS)
        .await?;
    test.set_block_default(&plank_fire, &Block::FIRE).await?;
    test.assert_block_present(&plank_fire, &Block::FIRE).await?;
    test.start_sequence()
        .then_execute_for(200, move |test| async move {
            test.assert_block_present(&sign, &Block::OAK_SIGN).await
        })
        .then_succeed();
    Ok(())
}

/// Vanilla `LivingEntity.hasLineOfSight` clips collision shapes: glass hides a target, air does not.
pub(super) async fn test_mobs_cannot_see_through_glass(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(7, 5, 3).await?;
    test.build_floor(7, 3, &Block::STONE).await?;
    let world = server_world(&test)?;
    let entity = |x| {
        Entity::new(
            world.clone(),
            test.absolute_vec(Vector3::new(x, 1.0, 1.5)),
            &EntityType::ZOMBIE,
        )
    };
    let (watcher, target) = (entity(1.5), entity(5.5));
    let eye_level = BlockPos::new(3, 2, 1);

    test.assert_true(
        watcher.has_line_of_sight(&target),
        "The target was hidden behind air",
    )?;
    for block in [&Block::GLASS, &Block::TINTED_GLASS] {
        test.set_block_default(&eye_level, block).await?;
        test.assert_false(
            watcher.has_line_of_sight(&target),
            "The target was visible through glass",
        )?;
    }
    test.succeed();
    Ok(())
}
