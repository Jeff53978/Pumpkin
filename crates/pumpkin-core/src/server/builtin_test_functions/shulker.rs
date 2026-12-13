use std::sync::Arc;

use pumpkin_data::Block;
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_gametest::{GameTestContext, GameTestResult};
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::mob::Mob;
use crate::entity::mob::shulker::ShulkerEntity;
use crate::entity::{Entity, EntityBase};
use crate::server::server_test_manager::server_world;

fn spawn_shulker(
    test: &GameTestContext,
    position: Vector3<f64>,
) -> GameTestResult<Arc<ShulkerEntity>> {
    let world = server_world(test)?;
    let shulker = ShulkerEntity::new(Entity::new(
        world.clone(),
        test.absolute_vec(position),
        &EntityType::SHULKER,
    ));
    test.assert_true(
        world.spawn_entity(shulker.clone()),
        "Could not spawn shulker",
    )?;
    Ok(shulker)
}

fn projectile(test: &GameTestContext, entity_type: &'static EntityType) -> GameTestResult<Entity> {
    Ok(Entity::new(
        server_world(test)?,
        test.absolute_vec(Vector3::new(0.5, 3.0, 0.5)),
        entity_type,
    ))
}

/// Arrows bounce off a closed shulker and hurt an open one.
pub(super) async fn test_closed_shulker_blocks_arrows(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 5, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    let shulker = spawn_shulker(&test, Vector3::new(2.5, 1.0, 2.5))?;
    shulker.get_mob_entity().set_no_ai(true);
    let arrow = projectile(&test, &EntityType::ARROW)?;
    let hit = |damage_type| {
        shulker.damage_with_context(shulker.as_ref(), 6.0, damage_type, None, Some(&arrow), None)
    };

    shulker.set_raw_peek(0);
    test.assert_false(hit(DamageType::ARROW), "An arrow hurt a closed shulker")?;
    shulker.set_raw_peek(100);
    test.assert_true(
        hit(DamageType::ARROW),
        "An arrow did not hurt an open shulker",
    )?;
    test.succeed();
    Ok(())
}

/// `Shulker.hitByShulkerBullet`: the first open shulker that teleports away always leaves a copy.
pub(super) async fn test_shulker_bullet_duplicates_shulker(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(17, 10, 17).await?;
    for y in [0, 4, 8] {
        for x in 0..17 {
            for z in 0..17 {
                test.set_block_default(&BlockPos::new(x, y, z), &Block::STONE)
                    .await?;
            }
        }
    }
    let shulker = spawn_shulker(&test, Vector3::new(8.5, 5.0, 8.5))?;
    let bullet = Arc::new(projectile(&test, &EntityType::SHULKER_BULLET)?);
    let (min, max) = test.absolute_bounds();
    let bounds = BoundingBox::new(min, max).expand_all(16.0);
    let old_position = shulker.get_entity().block_pos.load();

    test.start_sequence()
        .then_idle(5)
        .then_wait_until(move |test| {
            let (shulker, bullet) = (shulker.clone(), bullet.clone());
            async move {
                let living = &shulker.get_mob_entity().living_entity;
                living.set_health(living.get_max_health());
                living
                    .hurt_cooldown
                    .store(0, std::sync::atomic::Ordering::Relaxed);
                shulker.set_raw_peek(100);
                shulker.damage_with_context(
                    shulker.as_ref(),
                    4.0,
                    DamageType::MOB_PROJECTILE,
                    None,
                    Some(bullet.as_ref()),
                    None,
                );
                test.assert_true(
                    shulker.get_entity().block_pos.load() != old_position,
                    "The shulker has not teleported yet",
                )
            }
        })
        .then_execute(move |test| async move {
            let shulkers = server_world(&test)?
                .get_entities_of_type_at_box(&bounds, |entity_type| {
                    entity_type == &EntityType::SHULKER
                })
                .len();
            test.assert_true(
                shulkers == 2,
                format!("expected 2 shulkers after the bullet hit, found {shulkers}"),
            )
        })
        .then_succeed();
    Ok(())
}

/// `ShulkerDefenseAttackGoal` only runs for a shulker on a team.
pub(super) async fn test_team_shulker_attacks_monsters(
    test: GameTestContext,
) -> GameTestResult<()> {
    test.set_dimensions(7, 5, 5).await?;
    test.build_floor(7, 5, &Block::STONE).await?;
    let shulker = spawn_shulker(&test, Vector3::new(1.5, 1.0, 2.5))?;
    test.spawn_entity("minecraft:husk", Vector3::new(5.5, 1.0, 2.5))
        .await?
        .set_no_ai(true)?;
    let lonely = shulker.clone();
    let team = format!("shulker_{}", shulker.get_entity().entity_id);

    test.start_sequence()
        .then_idle(100)
        .then_execute(move |test| {
            let (shulker, team) = (lonely.clone(), team.clone());
            async move {
                test.assert_true(
                    shulker.get_mob_entity().get_target().is_none(),
                    "A shulker without a team attacked a monster",
                )?;
                let uuid = shulker.get_entity().entity_uuid;
                for command in [
                    format!("team add {team}"),
                    format!("team join {team} {uuid}"),
                ] {
                    test.execute_command(&BlockPos::new(1, 1, 1), &command)
                        .await?;
                }
                Ok(())
            }
        })
        .then_wait_until(move |test| {
            let shulker = shulker.clone();
            async move {
                test.assert_true(
                    shulker.get_mob_entity().get_target().is_some(),
                    "A shulker on a team ignored a monster",
                )?;
                test.assert_entity_present("minecraft:shulker_bullet").await
            }
        })
        .then_succeed();
    Ok(())
}
