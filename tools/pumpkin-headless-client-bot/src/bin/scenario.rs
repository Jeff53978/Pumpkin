//! Temporary driver: `scenario ADDR NAME STEP...` with steps `wait:MS`, `cmd:COMMAND`,
//! `use:HOTBAR`, `click:SLOT`, `respawn`, `pos`.
#[path = "../bot.rs"]
#[allow(dead_code)]
mod bot;

use bot::HeadlessBot;
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_protocol::{
    ServerPacket, VarInt,
    codec::item_stack_seralizer::OptionalItemStackHash,
    java::{
        client::play::{CKeepAlive, COpenScreen, CPlayerPosition},
        server::play::{
            SChatCommand, SClickSlot, SClientCommand, SConfirmTeleport, SKeepAlive, SPlayerLoaded,
            SSetHeldItem, SUseItem, SlotActionType,
        },
    },
    packet::MultiVersionJavaPacket,
    ser::NetworkReadExt,
};
use tokio::time::{Duration, Instant, timeout};

async fn pump(bot: &mut HeadlessBot, ms: u64, screen: &mut i32) {
    let end = Instant::now() + Duration::from_millis(ms);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let packet = match timeout(left, bot.reader.get_raw_packet()).await {
            Ok(Ok(packet)) => packet,
            Ok(Err(err)) => {
                println!("DISCONNECTED {err}");
                std::process::exit(0);
            }
            Err(_) => break,
        };
        let mut slice = &packet.payload[..];
        if packet.id == CKeepAlive::to_id(CURRENT_MC_VERSION) {
            let id = slice.get_i64_be().unwrap();
            bot.send_packet(&SKeepAlive { keep_alive_id: id }).await.unwrap();
        } else if packet.id == COpenScreen::to_id(CURRENT_MC_VERSION) {
            *screen = slice.get_var_int().unwrap().0;
            println!("SCREEN {screen}");
        } else if packet.id == CPlayerPosition::to_id(CURRENT_MC_VERSION) {
            let teleport = CPlayerPosition::read(&mut slice, &CURRENT_MC_VERSION).unwrap();
            bot.position = teleport.position;
            println!(
                "TELEPORT {:.1} {:.1} {:.1}",
                teleport.position.x, teleport.position.y, teleport.position.z
            );
            bot.send_packet(&SConfirmTeleport {
                teleport_id: teleport.teleport_id,
                position: teleport.position,
                yaw: teleport.yaw,
                pitch: teleport.pitch,
            })
            .await
            .unwrap();
            bot.send_packet(&SPlayerLoaded).await.unwrap();
        }
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut bot = HeadlessBot::connect_and_join(args[1].parse().unwrap(), &args[2])
        .await
        .unwrap();
    println!(
        "JOINED {:.1} {:.1} {:.1}",
        bot.position.x, bot.position.y, bot.position.z
    );
    let mut screen = 0;
    for step in &args[3..] {
        let (kind, value) = step.split_once(':').unwrap_or((step, ""));
        println!("STEP {step}");
        match kind {
            "wait" => pump(&mut bot, value.parse().unwrap(), &mut screen).await,
            "cmd" => bot
                .send_packet(&SChatCommand { command: value })
                .await
                .unwrap(),
            "use" => {
                let slot = value.parse().unwrap();
                bot.send_packet(&SSetHeldItem { slot }).await.unwrap();
                // `SUseItem` has no encoder: hand, sequence, yaw, pitch.
                let id = SUseItem::to_id(CURRENT_MC_VERSION);
                let mut data = vec![id as u8, 0, 1];
                data.extend_from_slice(&[0; 8]);
                assert!(id < 128);
                bot.writer.write_packet(data.into()).await.unwrap();
                bot.writer.flush().await.unwrap();
            }
            "click" => bot
                .send_packet(&SClickSlot {
                    sync_id: VarInt(screen),
                    revision: VarInt(0),
                    slot: value.parse().unwrap(),
                    button: 0,
                    mode: SlotActionType::Pickup,
                    length_of_array: VarInt(0),
                    array_of_changed_slots: Vec::new(),
                    carried_item: OptionalItemStackHash(None),
                })
                .await
                .unwrap(),
            "respawn" => bot
                .send_packet(&SClientCommand {
                    action_id: VarInt(0),
                })
                .await
                .unwrap(),
            "pos" => println!(
                "POS {:.1} {:.1} {:.1}",
                bot.position.x, bot.position.y, bot.position.z
            ),
            _ => panic!("unknown step {step}"),
        }
    }
}
