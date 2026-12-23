//! Entity movement: MOVE_ENTITY_POS, MOVE_ENTITY_POS_ROT, MOVE_ENTITY_ROT, ENTITY_POSITION_SYNC,
//! SET_ENTITY_MOTION, PLAYER_ROTATION, PLAYER_POSITION.

use super::legacy_bytes;
use crate::legacy::LegacyPacket;
use pumpkin_protocol::{
    ClientPacket, VarInt,
    codec::lp_vector_3d::LpVector3d,
    java::client::play::{
        CEntityPositionSync, CEntityPositionSyncSteps, CEntityVelocity, CMoveEntityPosRotSteps,
        CMoveEntityPosSteps, CPlayerPosition, CPlayerRotation, CUpdateEntityPos,
        CUpdateEntityPosRot, CUpdateEntityRot, DeltaStep, PositionStep,
    },
    ser::NetworkReadExt,
};
use pumpkin_util::{math::vector3::Vector3, version::JavaMinecraftVersion};

/// Smallest step in vanilla `VecDelta.Stepped`: the ticks and three shorts.
const MIN_BYTES_PER_DELTA_STEP: usize = 7;
/// Smallest `PositionStep`: three doubles and the ticks.
const MIN_BYTES_PER_POSITION_STEP: usize = 25;

struct SteppedMove<'a> {
    entity_id: VarInt,
    on_ground: bool,
    start_immediately: bool,
    steps: Vec<DeltaStep>,
    /// What follows the steps.
    rest: &'a [u8],
}

impl<'a> SteppedMove<'a> {
    /// `None` when the move is linear or malformed.
    fn read(mut payload: &'a [u8]) -> Option<Self> {
        let entity_id = payload.get_var_int().ok()?;
        let properties = payload.get_var_int().ok()?.0;
        let step_count = usize::try_from(properties >> 1).ok()?;
        if step_count == 0 {
            return None;
        }
        let start_immediately = payload.get_bool().ok()?;
        if step_count > payload.len() / MIN_BYTES_PER_DELTA_STEP {
            return None;
        }
        let mut steps = Vec::with_capacity(step_count);
        for _ in 0..step_count {
            let ticks = payload.get_var_int().ok()?;
            let delta = Vector3::new(
                payload.get_i16_be().ok()?,
                payload.get_i16_be().ok()?,
                payload.get_i16_be().ok()?,
            );
            steps.push(DeltaStep(delta, ticks));
        }
        Some(Self {
            entity_id,
            on_ground: properties & 1 != 0,
            start_immediately,
            steps,
            rest: payload,
        })
    }

    /// The whole move as one delta. Core sends a position sync when that does not fit.
    fn total(&self) -> Vector3<i16> {
        self.steps
            .iter()
            .fold(Vector3::new(0i16, 0, 0), |total, DeltaStep(delta, _)| {
                Vector3::new(
                    total.x.wrapping_add(delta.x),
                    total.y.wrapping_add(delta.y),
                    total.z.wrapping_add(delta.z),
                )
            })
    }
}

/// `packet` written by core's own writer, for layouts that start at 26.3.
fn stepped_bytes(packet: &impl ClientPacket, version: JavaMinecraftVersion) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    packet.write_packet_data(&mut out, &version).ok()?;
    Some(out)
}

/// Steps lose `startImmediately` in 26.3 and collapse to one delta before that.
pub fn pos_from_current(payload: &[u8], version: JavaMinecraftVersion) -> Option<Vec<u8>> {
    if let Some(stepped) = SteppedMove::read(payload) {
        let (id, on_ground) = (stepped.entity_id, stepped.on_ground);
        if version >= JavaMinecraftVersion::V_26_3 {
            return stepped_bytes(
                &CMoveEntityPosSteps(id, &stepped.steps, stepped.start_immediately, on_ground),
                version,
            );
        }
        return legacy_bytes(
            &CUpdateEntityPos::new(id, stepped.total(), on_ground),
            version,
        );
    }
    super::reencode_current::<CUpdateEntityPos>(payload, version)
}

/// See [`pos_from_current`].
pub fn pos_rot_from_current(payload: &[u8], version: JavaMinecraftVersion) -> Option<Vec<u8>> {
    if let Some(stepped) = SteppedMove::read(payload) {
        let (id, on_ground) = (stepped.entity_id, stepped.on_ground);
        let mut rest = stepped.rest;
        let yaw = rest.get_u8().ok()?;
        let pitch = rest.get_u8().ok()?;
        if version >= JavaMinecraftVersion::V_26_3 {
            return stepped_bytes(
                &CMoveEntityPosRotSteps(
                    id,
                    &stepped.steps,
                    stepped.start_immediately,
                    yaw,
                    pitch,
                    on_ground,
                ),
                version,
            );
        }
        return legacy_bytes(
            &CUpdateEntityPosRot::new(id, stepped.total(), yaw, pitch, on_ground),
            version,
        );
    }
    super::reencode_current::<CUpdateEntityPosRot>(payload, version)
}

/// On ground moved in front of the rotation in 26.3.
pub fn rot_from_current(payload: &[u8], version: JavaMinecraftVersion) -> Option<Vec<u8>> {
    super::reencode_current::<CUpdateEntityRot>(payload, version)
}

/// ENTITY_POSITION_SYNC, as `(client packet id, payload)`: since 26.3 a path replaces the
/// delta, 26.4 adds the head yaw and `startImmediately`; TELEPORT_ENTITY before 1.21.2. A
/// stepped path becomes its end position before 26.3.
// TODO: the velocity older clients expect is sent as zero.
pub fn position_sync_from_current(
    mut payload: &[u8],
    version: JavaMinecraftVersion,
) -> Option<(i32, Vec<u8>)> {
    let entity_id = payload.get_var_int().ok()?;
    let read_position = |payload: &mut &[u8]| {
        Some(Vector3::new(
            payload.get_f64_be().ok()?,
            payload.get_f64_be().ok()?,
            payload.get_f64_be().ok()?,
        ))
    };
    let mut steps = Vec::new();
    let mut start_immediately = false;
    let position = match payload.get_var_int().ok()?.0 {
        0 => read_position(&mut payload)?,
        1 => {
            let step_count = usize::try_from(payload.get_var_int().ok()?.0).ok()?;
            if step_count > payload.len() / MIN_BYTES_PER_POSITION_STEP {
                return None;
            }
            for _ in 0..step_count {
                let position = read_position(&mut payload)?;
                steps.push(PositionStep(position, payload.get_var_int().ok()?));
            }
            start_immediately = payload.get_bool().ok()?;
            steps.last()?.0
        }
        _ => return None,
    };
    let yaw = payload.get_f32_be().ok()?;
    let pitch = payload.get_f32_be().ok()?;
    let head_yaw = payload.get_f32_be().ok()?;
    let on_ground = payload.get_bool().ok()?;
    let client_id = CEntityPositionSync::legacy_id(version)?;
    if !steps.is_empty() && version >= JavaMinecraftVersion::V_26_3 {
        let packet = CEntityPositionSyncSteps(
            entity_id,
            &steps,
            start_immediately,
            yaw,
            pitch,
            head_yaw,
            on_ground,
        );
        return Some((client_id, stepped_bytes(&packet, version)?));
    }
    let packet = CEntityPositionSync::new(
        entity_id,
        position,
        Vector3::new(0.0, 0.0, 0.0),
        yaw,
        pitch,
        head_yaw,
        on_ground,
    );
    Some((client_id, legacy_bytes(&packet, version)?))
}

/// TELEPORT_ENTITY (vehicle teleport since 1.21.2): drops relative teleports before 1.21.2.
pub fn teleport_entity_from_current(
    mut payload: &[u8],
    version: JavaMinecraftVersion,
) -> Option<Vec<u8>> {
    if version >= JavaMinecraftVersion::V_1_21_2 {
        return Some(payload.to_vec());
    }
    let entity_id = payload.get_var_int().ok()?;
    let position = Vector3::new(
        payload.get_f64_be().ok()?,
        payload.get_f64_be().ok()?,
        payload.get_f64_be().ok()?,
    );
    let delta = Vector3::new(
        payload.get_f64_be().ok()?,
        payload.get_f64_be().ok()?,
        payload.get_f64_be().ok()?,
    );
    let yaw = payload.get_f32_be().ok()?;
    let pitch = payload.get_f32_be().ok()?;
    let relatives = payload.get_i32_be().ok()?;
    if relatives != 0 {
        return None;
    }
    let on_ground = payload.get_bool().ok()?;
    let packet = CEntityPositionSync::new(entity_id, position, delta, yaw, pitch, yaw, on_ground);
    legacy_bytes(&packet, version)
}

/// SET_ENTITY_MOTION: packed velocity since 1.21.9, three shorts before. Core's writer handles
/// every older layout.
pub fn entity_motion_from_current(
    mut payload: &[u8],
    version: JavaMinecraftVersion,
) -> Option<Vec<u8>> {
    let entity_id = payload.get_var_int().ok()?;
    let LpVector3d(velocity) = LpVector3d::read(&mut payload).ok()?;
    legacy_bytes(&CEntityVelocity::new(entity_id, velocity), version)
}

/// PLAYER_ROTATION: each angle got a relative flag in 1.21.9.
// TODO: relative rotations need the player's rotation (ViaBackwards `PlayerRotationStorage`);
// they are dropped. Core itself only sends absolute ones.
pub fn player_rotation_from_current(
    mut payload: &[u8],
    version: JavaMinecraftVersion,
) -> Option<Vec<u8>> {
    let yaw = payload.get_f32_be().ok()?;
    let relative_yaw = payload.get_bool().ok()?;
    let pitch = payload.get_f32_be().ok()?;
    let relative_pitch = payload.get_bool().ok()?;
    if relative_yaw || relative_pitch {
        return None;
    }
    legacy_bytes(&CPlayerRotation { yaw, pitch }, version)
}

/// PLAYER_POSITION: core's writer has every layout; before 1.21.2 the flags are a byte and
/// the teleport id comes last.
// TODO: the delta is dropped before 1.21.2; Via sends it as a separate entity motion
pub fn player_position_from_current(
    payload: &[u8],
    version: JavaMinecraftVersion,
) -> Option<Vec<u8>> {
    super::reencode_current::<CPlayerPosition>(payload, version)
}

#[cfg(test)]
mod tests {
    use crate::legacy::LegacyWrite;
    use pumpkin_data::packet::CURRENT_MC_VERSION;

    use super::*;

    const VERSIONS: [JavaMinecraftVersion; 3] = [
        JavaMinecraftVersion::V_1_21_11,
        JavaMinecraftVersion::V_1_12_2,
        JavaMinecraftVersion::V_1_7_6,
    ];

    fn check(
        packet: &impl LegacyWrite,
        translate: fn(&[u8], JavaMinecraftVersion) -> Option<Vec<u8>>,
    ) {
        let current = legacy_bytes(packet, CURRENT_MC_VERSION).unwrap();
        for version in VERSIONS {
            assert_eq!(
                translate(&current, version),
                legacy_bytes(packet, version),
                "{version:?}"
            );
        }
    }

    #[test]
    fn player_position_matches_direct_encode() {
        check(
            &CPlayerPosition::new(
                VarInt(3),
                Vector3::new(1.5, 64.0, -2.5),
                Vector3::new(0.0, 0.0, 0.0),
                90.0,
                10.0,
                Vec::new(),
            ),
            player_position_from_current,
        );
    }

    #[test]
    fn movement_matches_direct_encode() {
        let delta = Vector3::new(4096, -128, 300);
        for on_ground in [true, false] {
            check(
                &CUpdateEntityPos::new(VarInt(9), delta, on_ground),
                pos_from_current,
            );
            check(
                &CUpdateEntityPosRot::new(VarInt(9), delta, 64, 200, on_ground),
                pos_rot_from_current,
            );
            check(
                &CUpdateEntityRot::new(VarInt(9), 64, 200, on_ground),
                rot_from_current,
            );
        }
    }

    #[test]
    fn pos_keeps_steps_since_26_3_and_collapses_them_before() {
        // Entity 9, on ground, two steps that start immediately.
        let steps: [u8; 14] = [1, 0, 1, 0, 2, 0, 3, 2, 0, 4, 0, 5, 0, 6];
        let payload = [&[9, 5, 1], &steps[..]].concat();
        // 26.3 has no `startImmediately`.
        assert_eq!(
            pos_from_current(&payload, JavaMinecraftVersion::V_26_3),
            Some([&[9, 5], &steps[..]].concat())
        );
        let version = JavaMinecraftVersion::V_1_21_11;
        assert_eq!(
            pos_from_current(&payload, version),
            legacy_bytes(
                &CUpdateEntityPos::new(VarInt(9), Vector3::new(5, 7, 9), true),
                version
            )
        );
    }

    #[test]
    fn position_sync_keeps_steps_since_26_3_and_collapses_them_before() {
        let end = Vector3::new(1.5, 64.0, -2.25);
        let steps = [
            PositionStep(Vector3::new(1.0, 65.0, -2.0), VarInt(1)),
            PositionStep(end, VarInt(2)),
        ];
        let packet = CEntityPositionSyncSteps(VarInt(3), &steps, true, 90.0, 10.0, 45.0, true);
        let current = stepped_bytes(&packet, CURRENT_MC_VERSION).unwrap();

        let version = JavaMinecraftVersion::V_26_3;
        let expected = stepped_bytes(&packet, version).unwrap();
        // Without the head yaw and `startImmediately`.
        assert_eq!(expected.len() + 5, current.len());
        assert_eq!(
            position_sync_from_current(&current, version).map(|(_, payload)| payload),
            Some(expected)
        );

        let version = JavaMinecraftVersion::V_1_21_11;
        let zero = Vector3::new(0.0, 0.0, 0.0);
        let linear = CEntityPositionSync::new(VarInt(3), end, zero, 90.0, 10.0, 45.0, true);
        assert_eq!(
            position_sync_from_current(&current, version).map(|(_, payload)| payload),
            legacy_bytes(&linear, version)
        );
    }

    #[test]
    fn linear_position_sync_matches_direct_encode() {
        let zero = Vector3::new(0.0, 0.0, 0.0);
        let packet = CEntityPositionSync::new(
            VarInt(3),
            Vector3::new(1.5, 64.0, -2.25),
            zero,
            90.0,
            10.0,
            45.0,
            true,
        );
        let current = legacy_bytes(&packet, CURRENT_MC_VERSION).unwrap();
        for version in VERSIONS {
            let expected = (
                CEntityPositionSync::legacy_id(version).unwrap(),
                legacy_bytes(&packet, version).unwrap(),
            );
            assert_eq!(
                position_sync_from_current(&current, version),
                Some(expected)
            );
        }
    }

    #[test]
    fn entity_motion_uses_shorts_before_1_21_9() {
        for velocity in [Vector3::new(0.5, -0.25, 0.0), Vector3::new(0.0, 0.0, 0.0)] {
            let packet = CEntityVelocity::new(VarInt(7), velocity);
            let mut current = Vec::new();
            packet
                .write_packet_data(&mut current, &pumpkin_data::packet::CURRENT_MC_VERSION)
                .unwrap();
            let version = JavaMinecraftVersion::V_1_21_7;
            let mut expected = Vec::new();
            packet.write_legacy(&mut expected, &version).unwrap();
            assert_eq!(
                entity_motion_from_current(&current, version),
                Some(expected)
            );
        }
    }
}
