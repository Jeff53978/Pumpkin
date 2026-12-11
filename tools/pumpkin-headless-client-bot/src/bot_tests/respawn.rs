use std::sync::Arc;

use pumpkin_core::{
    command::{CommandSender, CommandSource},
    entity::EntityBase,
    server::Server,
    world::BlockFlags,
};
use pumpkin_data::{Block, dimension::Dimension};
use pumpkin_util::{
    math::{position::BlockPos, vector2::Vector2, vector3::Vector3},
    text::TextComponent,
};

use crate::{bot::HeadlessBot, bot_tests::chunk_reload::pump};

fn run(server: &Arc<Server>, world: &Arc<pumpkin_core::world::World>, command: &str) -> Result<(), String> {
    let source = CommandSource::new(
        CommandSender::Console,
        world.clone(),
        None,
        Vector3::new(0.0, 0.0, 0.0),
        Vector2::new(0.0, 0.0),
        "Bot".to_string(),
        TextComponent::text("Bot"),
        server.clone(),
    )
    .with_silent();
    server
        .command_dispatcher
        .load()
        .execute_input(command, &source)
        .map(|_| ())
        .map_err(|err| format!("/{command}: {}", err.message.get_text()))
}

fn platform(world: &Arc<pumpkin_core::world::World>, pos: BlockPos) {
    for dx in -1..=1 {
        for dz in -1..=1 {
            world.set_block_state(
                &BlockPos::new(pos.0.x + dx, pos.0.y - 1, pos.0.z + dz),
                Block::STONE.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
            for dy in 0..3 {
                world.set_block_state(
                    &BlockPos::new(pos.0.x + dx, pos.0.y + dy, pos.0.z + dz),
                    Block::AIR.default_state.id,
                    BlockFlags::NOTIFY_ALL,
                );
            }
        }
    }
}

async fn die_and_respawn(
    server: &Arc<Server>,
    bot: &mut HeadlessBot,
    name: &str,
) -> Result<Vector3<f64>, String> {
    let player = server.get_player_by_name(name).ok_or("missing player")?;
    let world = player.world();
    run(server, &world, &format!("kill {name}"))?;
    pump(bot, server, 5).await?;
    let player = server.get_player_by_name(name).ok_or("missing player")?;
    player.respawn().await;
    pump(bot, server, 20).await?;
    let player = server.get_player_by_name(name).ok_or("missing player")?;
    Ok(player.position())
}

pub async fn run_respawn_test(
    server: &Arc<Server>,
    bot: &mut HeadlessBot,
    summary_lines: &mut Vec<String>,
) -> Result<(), String> {
    let name = bot.name.clone();
    let player = server.get_player_by_name(&name).ok_or("missing player")?;
    let world = player.world();
    let origin = player.position();
    let base = BlockPos::new(origin.x as i32, origin.y as i32 + 6, origin.z as i32);

    // /spawnpoint
    let sp = BlockPos::new(base.0.x + 5, base.0.y, base.0.z + 5);
    platform(&world, sp);
    run(server, &world, &format!("spawnpoint {name} {} {} {}", sp.0.x, sp.0.y, sp.0.z))?;
    let at = die_and_respawn(server, bot, &name).await?;
    println!("spawnpoint {sp:?} -> respawned at {at:?}");
    let spawnpoint_ok = (at.x - (f64::from(sp.0.x) + 0.5)).abs() < 1.0
        && (at.z - (f64::from(sp.0.z) + 0.5)).abs() < 1.0
        && (at.y - f64::from(sp.0.y)).abs() < 1.5;

    // Bed
    let bed = BlockPos::new(base.0.x - 5, base.0.y, base.0.z - 5);
    platform(&world, bed);
    let mut foot = pumpkin_data::block_properties::WhiteBedLikeProperties::default(&Block::RED_BED);
    foot.facing = pumpkin_data::block_properties::HorizontalFacing::South;
    foot.part = pumpkin_data::block_properties::BedPart::Foot;
    let mut head = foot;
    head.part = pumpkin_data::block_properties::BedPart::Head;
    world.set_block_state(&bed, foot.to_state_id(&Block::RED_BED), BlockFlags::NOTIFY_ALL);
    world.set_block_state(
        &BlockPos::new(bed.0.x, bed.0.y, bed.0.z + 1),
        head.to_state_id(&Block::RED_BED),
        BlockFlags::NOTIFY_ALL,
    );
    let player = server.get_player_by_name(&name).ok_or("missing player")?;
    player.set_respawn_point(Dimension::OVERWORLD, BlockPos::new(bed.0.x, bed.0.y, bed.0.z + 1), 0.0, 0.0, false);
    {
        let head_pos = BlockPos::new(bed.0.x, bed.0.y, bed.0.z + 1);
        println!("bed head block: {} point: {:?}", world.get_block(&head_pos).name, player.respawn_point.lock().unwrap().as_ref().map(|p| (p.position, p.world.clone(), p.force)));
        let calc = player.calculate_respawn_point().await;
        println!("calculated before death: {:?}", calc.map(|c| c.position));
    }
    let at = die_and_respawn(server, bot, &name).await?;
    println!("bed {bed:?} -> respawned at {at:?}");
    let bed_ok = (at.x - f64::from(bed.0.x)).abs() < 3.0 && (at.z - f64::from(bed.0.z)).abs() < 3.0;

    // World spawn
    let player = server.get_player_by_name(&name).ok_or("missing player")?;
    *player.respawn_point.lock().unwrap() = None;
    let ws = BlockPos::new(base.0.x + 40, base.0.y, base.0.z - 40);
    world.level.get_or_fetch_chunk(Vector2::new(ws.0.x >> 4, ws.0.z >> 4), |_| ()).await;
    run(server, &world, &format!("setworldspawn {} {} {}", ws.0.x, ws.0.y, ws.0.z))?;
    let at = die_and_respawn(server, bot, &name).await?;
    println!("worldspawn {ws:?} -> respawned at {at:?}");
    let ws_ok = (at.x - f64::from(ws.0.x)).abs() <= 11.0 && (at.z - f64::from(ws.0.z)).abs() <= 11.0;

    if !(spawnpoint_ok && bed_ok && ws_ok) {
        return Err(format!(
            "respawn wrong: spawnpoint {spawnpoint_ok}, bed {bed_ok}, world spawn {ws_ok}"
        ));
    }
    summary_lines.push("[PASS] bot:respawn_spawnpoint_bed_worldspawn".into());
    Ok(())
}
