//! The block half of vanilla `VibrationSystem`: one pending vibration travelling to a sensor.

use std::sync::Mutex;

use pumpkin_data::game_event::{GameEvent, PositionSourceType};
use pumpkin_data::particle::Particle;
use pumpkin_protocol::{
    codec::var_int::VarInt, java::client::play::CParticle, ser::NetworkWriteExt,
};
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};

use crate::world::World;

const PARTICLE_SEND_DISTANCE: f64 = 32.0;

#[derive(Clone, Copy)]
struct Vibration {
    distance: f32,
    frequency: u8,
}

#[derive(Default)]
struct State {
    /// The best vibration heard this tick, and the tick.
    candidate: Option<(Vibration, Vector3<f64>, i64)>,
    /// The vibration on its way, and the ticks it still has to travel.
    current: Option<(Vibration, i32)>,
}

#[derive(Default)]
pub struct PendingVibration(Mutex<State>);

impl PendingVibration {
    /// Vanilla `VibrationSelector`: of one tick's vibrations the nearest wins, then the one with
    /// the higher frequency. Nothing is heard while one is already travelling.
    pub fn offer(&self, event: GameEvent, source: Vector3<f64>, distance: f32, time: i64) {
        let frequency = event.vibration_frequency();
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.current.is_some() {
            return;
        }
        let better = state.candidate.is_none_or(|(best, _, tick)| {
            tick == time
                && (distance < best.distance
                    || (distance == best.distance && frequency > best.frequency))
        });
        if better {
            state.candidate = Some((
                Vibration {
                    distance,
                    frequency,
                },
                source,
                time,
            ));
        }
    }

    /// Advances one tick. Returns the distance and frequency of a vibration that just arrived.
    pub fn tick(&self, world: &World, sensor: &BlockPos) -> Option<(f32, u8)> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.current.is_none()
            && let Some((vibration, source, tick)) = state.candidate
            && tick < world.get_world_age()
        {
            let delay = vibration.distance.floor() as i32;
            state.candidate = None;
            state.current = Some((vibration, delay));
            send_particle(world, source, sensor, delay);
        }
        let (vibration, delay) = state.current?;
        if delay > 1 {
            state.current = Some((vibration, delay - 1));
            return None;
        }
        state.current = None;
        Some((vibration.distance, vibration.frequency))
    }
}

fn send_particle(world: &World, from: Vector3<f64>, to: &BlockPos, delay: i32) {
    let mut payload = Vec::new();
    if VarInt(PositionSourceType::Block.to_id())
        .encode(&mut payload)
        .and_then(|()| payload.write_i64_be(to.as_long()))
        .and_then(|()| VarInt(delay).encode(&mut payload))
        .is_err()
    {
        return;
    }
    let packet = CParticle::new(
        false,
        false,
        from,
        Vector3::new(0.0, 0.0, 0.0),
        0.0,
        1,
        VarInt(i32::from(Particle::Vibration.to_id())),
        &payload,
    );
    for player in world.players.load().iter() {
        if player.position().squared_distance_to_vec(&from)
            <= PARTICLE_SEND_DISTANCE * PARTICLE_SEND_DISTANCE
        {
            player.try_send_client_packet(&packet);
        }
    }
}
