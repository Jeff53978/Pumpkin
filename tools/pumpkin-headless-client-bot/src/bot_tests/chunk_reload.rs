use std::{sync::Arc, time::Duration};

use pumpkin_core::{
    entity::EntityBase,
    server::Server,
    world::{BlockFlags, World},
};
use pumpkin_data::{
    Block, BlockStateId,
    block_properties::{FacingHopper, HopperLikeProperties},
    item_stack::ItemStack,
    packet::CURRENT_MC_VERSION,
};
use pumpkin_protocol::{
    ServerPacket,
    java::{
        client::play::{CChunkBatchEnd, CPlayerPosition},
        server::play::{SChunkBatch, SConfirmTeleport},
    },
    packet::MultiVersionJavaPacket,
};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2, vector3::Vector3};
use tokio::time::timeout;

use crate::bot::HeadlessBot;

fn hopper_state(facing: FacingHopper) -> BlockStateId {
    let mut props = HopperLikeProperties::default(&Block::HOPPER);
    props.facing = facing;
    props.enabled = true;
    props.to_state_id(&Block::HOPPER)
}

/// Answers whatever the server sends so chunk sending and teleports keep going.
pub async fn pump(bot: &mut HeadlessBot, server: &Arc<Server>, ticks: usize) -> Result<(), String> {
    let batch_end = CChunkBatchEnd::to_id(CURRENT_MC_VERSION);
    let position = CPlayerPosition::to_id(CURRENT_MC_VERSION);
    for _ in 0..ticks {
        server.tick();
        loop {
            match timeout(Duration::from_millis(2), bot.reader.get_raw_packet()).await {
                Ok(Ok(pkt)) => {
                    if pkt.id == batch_end {
                        bot.send_packet(&SChunkBatch {
                            chunks_per_tick: 9.0,
                        })
                        .await?;
                    } else if pkt.id == position {
                        let mut slice = &pkt.payload[..];
                        let p = CPlayerPosition::read(&mut slice, &CURRENT_MC_VERSION)
                            .map_err(|e| format!("{e}"))?;
                        bot.position = p.position;
                        bot.send_packet(&SConfirmTeleport {
                            teleport_id: p.teleport_id,
                            position: p.position,
                            yaw: p.yaw,
                            pitch: p.pitch,
                        })
                        .await?;
                        bot.move_to(p.position, false).await?;
                    }
                }
                Ok(Err(e)) => return Err(format!("bot read: {e}")),
                Err(_) => break,
            }
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    Ok(())
}

fn item_hopper(world: &Arc<World>, hoppers: &[BlockPos]) -> Vec<usize> {
    hoppers
        .iter()
        .enumerate()
        .filter(|(_, pos)| {
            world
                .get_block_entity(pos)
                .and_then(|be| be.get_inventory())
                .is_some_and(|inv| !inv.get_stack(0).is_empty())
        })
        .map(|(i, _)| i)
        .collect()
}

pub async fn run_chunk_reload_test(
    server: &Arc<Server>,
    bot: &mut HeadlessBot,
    summary_lines: &mut Vec<String>,
) -> Result<(), String> {
    let player = server
        .get_player_by_name(&bot.name)
        .ok_or("Missing player")?;
    let world = player.world();
    let origin = player.position();
    // Far enough from the other bot at spawn that this area can really unload.
    let site = Vector3::new(origin.x + 480.0, origin.y + 10.0, origin.z + 480.0);
    let base = BlockPos::new(site.x as i32, site.y as i32, site.z as i32);
    let chunk = Vector2::new(base.0.x >> 4, base.0.z >> 4);
    let stand = Vector3::new(site.x + 0.5, site.y + 2.0, site.z - 3.5);
    player.teleport(stand, None, None, world.clone());
    for _ in 0..200 {
        pump(bot, server, 10).await?;
        if world.level.is_chunk_loaded(&chunk)
            && world.level.is_chunk_loaded(&Vector2::new((base.0.x + 7) >> 4, (base.0.z + 3) >> 4))
        {
            break;
        }
    }
    pump(bot, server, 50).await?;
    for dx in -6..=6 {
        for dz in -8..=2 {
            world.set_block_state(
                &BlockPos::new(base.0.x + dx, base.0.y - 1, base.0.z + dz),
                Block::STONE.default_state.id,
                BlockFlags::NOTIFY_ALL,
            );
        }
    }
    for dx in -1..=3 {
        for dz in -1..=3 {
            for dy in 0..4 {
                world.set_block_state(
                    &BlockPos::new(base.0.x + dx, base.0.y + dy, base.0.z + dz),
                    if dy == 0 {
                        Block::STONE.default_state.id
                    } else {
                        Block::AIR.default_state.id
                    },
                    BlockFlags::NOTIFY_ALL,
                );
            }
        }
    }
    let y = base.0.y + 1;
    let hoppers = [
        (BlockPos::new(base.0.x, y, base.0.z), FacingHopper::East),
        (BlockPos::new(base.0.x + 1, y, base.0.z), FacingHopper::South),
        (BlockPos::new(base.0.x + 1, y, base.0.z + 1), FacingHopper::West),
        (BlockPos::new(base.0.x, y, base.0.z + 1), FacingHopper::North),
    ];
    for (pos, facing) in &hoppers {
        world.set_block_state(pos, hopper_state(*facing), BlockFlags::NOTIFY_ALL);
    }
    let positions: Vec<BlockPos> = hoppers.iter().map(|(p, _)| *p).collect();
    let item = pumpkin_data::item::Item::from_registry_key("diamond").ok_or("no diamond")?;
    let inv = world
        .get_block_entity(&positions[0])
        .and_then(|be| be.get_inventory())
        .ok_or("no hopper inventory")?;
    inv.set_stack(0, ItemStack::new(1, item));
    inv.mark_dirty();

    // A sealed dark room, like a mob farm spawning platform.
    let room = BlockPos::new(base.0.x - 5, base.0.y + 1, base.0.z - 6);
    for dx in 0..5 {
        for dy in 0..5 {
            for dz in 0..5 {
                let edge = dx == 0 || dx == 4 || dy == 0 || dy == 4 || dz == 0 || dz == 4;
                world.set_block_state(
                    &BlockPos::new(room.0.x + dx, room.0.y + dy, room.0.z + dz),
                    if edge {
                        Block::STONE.default_state.id
                    } else {
                        Block::AIR.default_state.id
                    },
                    BlockFlags::NOTIFY_ALL,
                );
            }
        }
    }
    let inside = BlockPos::new(room.0.x + 2, room.0.y + 2, room.0.z + 2);
    pump(bot, server, 100).await?;
    let light_before = (
        world.get_sky_light_level(&inside),
        world.get_block_light_level(&inside),
    );
    println!("room light before: {light_before:?}");

    // Before: the clock must cycle.
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..60 {
        pump(bot, server, 1).await?;
        for i in item_hopper(&world, &positions) {
            seen.insert(i);
        }
    }
    println!("before unload: item seen in hoppers {seen:?}");
    if seen.len() < 3 {
        return Err(format!("clock does not cycle before unload: {seen:?}"));
    }

    // Leave far away, long enough for the chunks to unload.
    let far = Vector3::new(origin.x - 2000.0, origin.y, origin.z);
    player.teleport(far, None, None, world.clone());
    for round in 0..120 {
        pump(bot, server, 20).await?;
        if round % 5 == 0 {
            let p = player.position();
            println!("round {round}: player at {:.0},{:.0},{:.0} loaded={} bot_pos={:.0}", p.x, p.y, p.z, world.level.is_chunk_loaded(&chunk), bot.position.x);
        }
        if !world.level.is_chunk_loaded(&chunk) {
            println!("chunk unloaded after {} ticks", (round + 1) * 20);
            break;
        }
    }
    let unloaded = !world.level.is_chunk_loaded(&chunk);
    println!("chunk unloaded: {unloaded}");

    player.teleport(stand, None, None, world.clone());
    pump(bot, server, 200).await?;
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..60 {
        pump(bot, server, 1).await?;
        for i in item_hopper(&world, &positions) {
            seen.insert(i);
        }
    }
    let light_after = (
        world.get_sky_light_level(&inside),
        world.get_block_light_level(&inside),
    );
    println!("room light after: {light_after:?}");
    if light_after != light_before {
        return Err(format!(
            "room light changed over a chunk reload: {light_before:?} -> {light_after:?}"
        ));
    }
    println!("after reload: item seen in hoppers {seen:?}");
    if seen.len() < 3 {
        return Err(format!(
            "hopper clock broke after chunk reload (unloaded={unloaded}): {seen:?}"
        ));
    }
    summary_lines.push("[PASS] bot:hopper_clock_survives_chunk_reload".into());
    Ok(())
}
