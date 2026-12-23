//! The locator bar: vanilla `ServerWaypointManager` with the connections of
//! `WaypointTransmitter`, for players.

use std::sync::{Arc, PoisonError};

use pumpkin_data::attributes::Attributes;
use pumpkin_protocol::java::client::play::{
    CWaypoint, TrackedWaypoint, WaypointIcon, WaypointOperation, WaypointTarget,
};

use super::World;
use crate::entity::{EntityBase, player::Player};

/// `WaypointTransmitter.REALLY_FAR_DISTANCE`
const REALLY_FAR_DISTANCE: f64 = 332.0;
/// Half a degree, from `EntityAzimuthConnection.update`.
const MIN_AZIMUTH_CHANGE: f32 = 0.008_726_646;

/// The icon set with `/waypoint modify`.
#[derive(Clone, Debug, Default)]
pub struct LocatorBarIcon {
    pub style: Option<String>,
    pub color: Option<i32>,
}

/// Vanilla `LivingEntity.makeWaypointConnectionWith`: how `receiver` sees `source`, `None` when
/// it doesn't.
fn target_for(source: &Player, receiver: &Player) -> Option<WaypointTarget> {
    let transmit_range = if source.get_entity().is_sneaking() {
        0.0
    } else {
        source
            .living_entity
            .get_attribute_value(&Attributes::WAYPOINT_TRANSMIT_RANGE)
    };
    let receive_range = receiver
        .living_entity
        .get_attribute_value(&Attributes::WAYPOINT_RECEIVE_RANGE);
    if transmit_range <= 0.0 || receive_range <= 0.0 {
        return None;
    }

    let source_pos = source.position();
    let receiver_pos = receiver.position();
    let distance = source_pos.squared_distance_to_vec(&receiver_pos).sqrt();
    // `WaypointTransmitter.doesSourceIgnoreReceiver`
    if !receiver.is_spectator()
        && (source.is_spectator() || distance >= transmit_range.min(receive_range))
    {
        return None;
    }

    if distance > REALLY_FAR_DISTANCE {
        let direction = receiver_pos - source_pos;
        return Some(WaypointTarget::Azimuth(
            direction.x.atan2(-direction.z) as f32
        ));
    }
    let entity = source.get_entity();
    let chunk = entity.chunk_pos.load();
    if receiver
        .watched_section
        .load()
        .is_within_distance(chunk.x, chunk.y)
    {
        Some(WaypointTarget::Position(entity.block_pos.load()))
    } else {
        Some(WaypointTarget::Chunk {
            x: chunk.x,
            z: chunk.y,
        })
    }
}

/// What to send when a shown waypoint moves from `previous` to `next`.
fn operation(previous: Option<WaypointTarget>, next: WaypointTarget) -> Option<WaypointOperation> {
    match (previous, next) {
        (Some(WaypointTarget::Azimuth(old)), WaypointTarget::Azimuth(new)) => {
            ((new - old).abs() > MIN_AZIMUTH_CHANGE).then_some(WaypointOperation::Update)
        }
        (Some(WaypointTarget::Position(old)), WaypointTarget::Position(new)) => {
            (old != new).then_some(WaypointOperation::Update)
        }
        (Some(old @ WaypointTarget::Chunk { .. }), WaypointTarget::Chunk { .. }) => {
            (old != next).then_some(WaypointOperation::Update)
        }
        // A new waypoint, or one that changes kind.
        _ => Some(WaypointOperation::Track),
    }
}

/// Brings the locator bar of every player in `world` up to date.
pub fn tick(world: &World) {
    let players = world.players.load();
    let enabled = world.level_info.load().game_rules.locator_bar;
    for receiver in players.iter() {
        if receiver.client.java().is_none() || !receiver.has_client_loaded() {
            continue;
        }
        let mut shown = receiver
            .shown_waypoints
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if shown.is_empty() && (!enabled || players.len() == 1) {
            continue;
        }

        shown.retain(|uuid, _| {
            let keep = enabled && players.iter().any(|player| player.gameprofile.id == *uuid);
            if !keep {
                receiver.try_send_client_packet(&CWaypoint::remove(*uuid));
            }
            keep
        });
        if !enabled {
            continue;
        }

        for source in players.iter() {
            if Arc::ptr_eq(source, receiver) {
                continue;
            }
            let uuid = source.gameprofile.id;
            let Some(target) = target_for(source, receiver) else {
                if shown.remove(&uuid).is_some() {
                    receiver.try_send_client_packet(&CWaypoint::remove(uuid));
                }
                continue;
            };
            let Some(operation) = operation(shown.get(&uuid).copied(), target) else {
                continue;
            };
            let icon = source
                .locator_bar_icon
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            receiver.try_send_client_packet(&CWaypoint::new(
                operation,
                TrackedWaypoint {
                    identifier: uuid,
                    icon: Some(WaypointIcon {
                        style: icon.style.as_deref(),
                        color: icon.color,
                    }),
                    target,
                },
            ));
            shown.insert(uuid, target);
        }
    }
}

/// Changes the icon of `source` and shows it anew to everyone who sees it, like vanilla
/// `WaypointCommand.mutateIcon`.
pub fn change_icon(world: &World, source: &Player, change: impl FnOnce(&mut LocatorBarIcon)) {
    change(
        &mut source
            .locator_bar_icon
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    for player in world.players.load().iter() {
        // The next tick tracks it again.
        player
            .shown_waypoints
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&source.gameprofile.id);
    }
}
