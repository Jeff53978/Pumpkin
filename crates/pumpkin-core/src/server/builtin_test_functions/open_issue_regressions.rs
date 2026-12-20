//! One test per open upstream issue that states the expected vanilla behaviour. The matching
//! test instances are optional, so a bug that is still open does not fail the whole run.

use std::sync::{Arc, atomic::Ordering::Relaxed};

use pumpkin_data::{
    Block, HorizontalFacingExt,
    block_properties::{BedPart, WhiteBedLikeProperties},
};
use pumpkin_gametest::{GameTestContext, GameTestError, GameTestResult};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::{GameMode, math::position::BlockPos, math::vector3::Vector3};
use pumpkin_world::world::BlockFlags;

use crate::{
    block::blocks::redstone::daylight_detector::DaylightDetectorBlock,
    entity::{
        EntityBase,
        player::{ClientMove, Player},
    },
    server::server_test_manager::server_world,
};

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

fn find_player(test: &GameTestContext, name: &str) -> GameTestResult<Arc<Player>> {
    server_world(test)?
        .get_player_by_name(name)
        .ok_or_else(|| GameTestError::World("the simulated player is not in the world".to_string()))
}

/// Pumpkin-MC/Pumpkin#4940: a detector that ticks after its block was replaced changes nothing.
pub(super) async fn test_daylight_detector_update_skips_other_blocks(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(3, 3, 3).await?;
    let world = server_world(&test)?;
    for block in [&Block::OAK_LOG, &Block::OAK_STAIRS, &Block::GRASS_BLOCK] {
        test.set_block_default(&ORIGIN, block).await?;
        DaylightDetectorBlock::update_signal_strength(&world, &test.absolute_pos(&ORIGIN));
        test.assert_block_state(&ORIGIN, block.default_state.id)
            .await?;
    }
    test.succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4716 and #4717: macros take their arguments from the command or from
/// storage, and a backslash continues the line.
pub(super) async fn test_function_macro_with_storage(test: GameTestContext) -> GameTestResult<()> {
    const FUNCTION: &str = "function pumpkin:macro_places_block";
    // In the middle, so two blocks to the east are inside at every rotation
    const ORIGIN: BlockPos = BlockPos(Vector3::new(3, 1, 3));
    test.set_dimensions(7, 3, 7).await?;
    test.execute_command(
        &ORIGIN,
        &format!("{FUNCTION} {{dx:1,block:\"minecraft:gold_block\"}}"),
    )
    .await?;
    // Fails when a parallel run already stored the same values
    let _ = test
        .execute_command(
        &ORIGIN,
        "data merge storage gametest:macro {in:{dx:2b,block:\"minecraft:diamond_block\"},text:\"a\"}",
    )
    .await;
    test.execute_command(
        &ORIGIN,
        &format!("{FUNCTION} with storage gametest:macro in"),
    )
    .await?;
    for arguments in ["", " {dx:1}", " with storage gametest:macro text"] {
        let result = test
            .execute_command(&ORIGIN, &format!("{FUNCTION}{arguments}"))
            .await;
        test.assert_true(result.is_err(), format!("'{arguments}' is not enough"))?;
    }
    // `~1` is absolute, the structure may be rotated
    let origin = test.absolute_pos(&ORIGIN);
    let world = server_world(&test)?;
    for (distance, block) in [(1, &Block::GOLD_BLOCK), (2, &Block::DIAMOND_BLOCK)] {
        let position = origin.add(distance, 0, 0);
        test.assert_true(
            world.get_block(&position) == block,
            format!("the macro placed {}", block.name),
        )?;
    }
    test.succeed();
    Ok(())
}

async fn check_surface(test: &GameTestContext, heightmap: &str, y: i32) -> GameTestResult<()> {
    test.execute_command(
        &ORIGIN,
        &format!("execute positioned over {heightmap} run setblock ~ ~ ~ minecraft:gold_block"),
    )
    .await?;
    test.assert_block_present(&BlockPos::new(1, y, 1), &Block::GOLD_BLOCK)
        .await
}

/// Pumpkin-MC/Pumpkin#4807: `positioned over` uses the heightmap it is given.
pub(super) async fn test_positioned_over_heightmaps(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(3, 8, 3).await?;
    let place = async |y: i32, block: &str| {
        test.execute_command(
            &BlockPos::new(1, y, 1),
            &format!("setblock ~ ~ ~ minecraft:{block} strict"),
        )
        .await
    };
    for (y, block) in [(1, "stone"), (2, "water"), (3, "oak_leaves"), (4, "torch")] {
        place(y, block).await?;
    }
    // Each marker replaces the block above the surface, which goes back afterwards
    for (heightmap, y, restore) in [
        ("world_surface", 5, "air"),
        ("motion_blocking", 4, "torch"),
        ("motion_blocking_no_leaves", 3, "oak_leaves"),
        ("ocean_floor", 4, "air"),
    ] {
        check_surface(&test, heightmap, y).await?;
        place(y, restore).await?;
    }
    place(3, "air").await?;
    check_surface(&test, "ocean_floor", 2).await?;
    test.assert_true(
        test.execute_command(
            &ORIGIN,
            "execute positioned 29000000 0 29000000 positioned over world_surface run seed",
        )
        .await
        .is_err(),
        "an unloaded position is an error",
    )?;
    test.succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4853: a smoker that is saved and loaded keeps its items and progress.
pub(super) async fn test_smoker_keeps_its_contents(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 3, 3).await?;
    let copy = BlockPos::new(3, 1, 1);
    test.set_block_default(&ORIGIN, &Block::SMOKER).await?;
    test.set_container_item(&ORIGIN, 0, "minecraft:beef", 5)
        .await?;
    test.set_container_item(&ORIGIN, 1, "minecraft:coal", 3)
        .await?;
    test.start_sequence()
        .then_idle(20)
        .then_execute(move |test| async move {
            let saved: NbtCompound = test.block_entity_nbt(&ORIGIN).await?.ok_or_else(|| {
                GameTestError::World("the smoker has no block entity".to_string())
            })?;
            test.assert_true(
                saved.get_short("cooking_time_spent").unwrap_or(0) > 0,
                "the smoker is cooking",
            )?;
            test.set_block_with_nbt(&copy, Block::SMOKER.default_state.id, &saved)
                .await?;
            test.assert_container_contains_count(&copy, "minecraft:beef", 5)
                .await?;
            test.assert_container_contains_count(&copy, "minecraft:coal", 2)
                .await
        })
        .then_succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4951: the server follows a jump, so a hit in the air does not pull the
/// player down.
pub(super) async fn test_knockback_after_a_jump_keeps_the_upward_speed(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(5, 6, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    let player = test
        .spawn_simulated_player(
            "JumpPlayer",
            Vector3::new(2.5, 1.0, 2.5),
            GameMode::Survival,
        )
        .await?;
    let player = find_player(&test, player.name())?;
    test.start_sequence()
        .then_idle(5)
        .then_execute(move |test| {
            let player = player.clone();
            async move {
                let server = server_world(&test)?
                    .server
                    .upgrade()
                    .ok_or_else(|| GameTestError::World("the server stopped".to_string()))?;
                let entity = player.get_entity();
                entity.on_ground.store(true, Relaxed);
                player.apply_client_move(
                    &server,
                    ClientMove {
                        position: Some(entity.pos.load().add_raw(0.0, 0.42, 0.0)),
                        yaw: None,
                        pitch: None,
                        head_yaw: None,
                        on_ground: false,
                        horizontal_collision: false,
                    },
                );
                let jump = entity.velocity.load().y;
                test.assert_true(
                    (jump - 0.42).abs() < 1.0e-3,
                    format!("a jump gives 0.42 upwards, got {jump}"),
                )?;
                entity.apply_knockback(0.4, 1.0, 0.0, None);
                let knockback = entity.velocity.load();
                test.assert_true(
                    knockback.y == jump && knockback.x < -0.3,
                    format!("a hit in the air keeps the vertical speed, got {knockback:?}"),
                )
            }
        })
        .then_succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4710: a boat that loses its player in the air keeps falling.
pub(super) async fn test_abandoned_boat_falls(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 10, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    let boat = test
        .spawn_entity("minecraft:oak_boat", Vector3::new(2.5, 7.0, 2.5))
        .await?
        .entity_id();
    let player = test
        .spawn_simulated_player(
            "BoatPlayer",
            Vector3::new(2.5, 7.0, 2.5),
            GameMode::Survival,
        )
        .await?;
    let player = find_player(&test, player.name())?;
    let find_boat = move |test: &GameTestContext| {
        server_world(test)?
            .get_entity_by_id(boat)
            .ok_or_else(|| GameTestError::World("the boat is gone".to_string()))
    };
    let start = test.absolute_vec(Vector3::new(2.5, 7.0, 2.5)).y;
    test.start_sequence()
        .then_execute(move |test| {
            let player = player.clone();
            async move {
                let boat = find_boat(&test)?;
                let mounted = boat
                    .get_entity()
                    .add_passenger(boat.clone(), player.clone());
                test.assert_true(mounted, "the player is in the boat")?;
                boat.get_entity().remove_passenger(player.entity_id());
                Ok(())
            }
        })
        .then_wait_until(move |test| async move {
            let boat = find_boat(&test)?;
            let fallen = start - boat.get_entity().pos.load().y;
            test.assert_true(
                fallen > 5.9 && boat.get_entity().on_ground.load(Relaxed),
                format!("the boat reaches the floor, it fell {fallen}"),
            )
        })
        .then_succeed();
    Ok(())
}

/// Pumpkin-MC/Pumpkin#4870: a player who leaves a bed stands beside it.
pub(super) async fn test_waking_player_stands_next_to_the_bed(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(7, 5, 7).await?;
    test.build_floor(7, 7, &Block::STONE).await?;
    let foot = BlockPos::new(3, 1, 3);
    let mut props = WhiteBedLikeProperties::default(&Block::WHITE_BED);
    props.part = BedPart::Foot;
    // The facing does not turn with the structure, so the head has to be placed absolutely
    let head = test
        .absolute_pos(&foot)
        .offset(props.facing.to_block_direction().to_offset());
    test.set_block(&foot, props.to_state_id(&Block::WHITE_BED))
        .await?;
    props.part = BedPart::Head;
    let world = server_world(&test)?;
    world.set_block_state(
        &head,
        props.to_state_id(&Block::WHITE_BED),
        BlockFlags::NOTIFY_LISTENERS,
    );
    let player = test
        .spawn_simulated_player("BedPlayer", Vector3::new(1.5, 1.0, 1.5), GameMode::Survival)
        .await?;
    let player = find_player(&test, player.name())?;
    player.sleep(head);
    player.stop_sleep_in_bed(false, true);

    let position = player.get_entity().pos.load();
    let floor = f64::from(test.absolute_pos(&foot).0.y);
    test.assert_true(
        (position.y - floor).abs() < 1.0e-6,
        format!("the player stands on the floor, not at {position:?}"),
    )?;
    test.assert_true(
        world.get_block(&BlockPos::floored_v(position)) == &Block::AIR,
        "the player does not stand in the bed",
    )?;
    test.succeed();
    Ok(())
}
