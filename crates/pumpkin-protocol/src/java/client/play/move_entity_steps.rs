use pumpkin_data::packet::clientbound::play::{
    ENTITY_POSITION_SYNC, MOVE_ENTITY_POS, MOVE_ENTITY_POS_ROT,
};
use pumpkin_util::{math::vector3::Vector3, version::JavaMinecraftVersion};

use crate::{
    ClientPacket, VarInt,
    packet::MultiVersionJavaPacket,
    ser::{NetworkWriteExt, WritingError},
};

// The types here are tuple structs without `#[java_packet]`, which keeps them out of the plugin
// WIT. Stepped paths exist since 26.3.

/// Vanilla `VecDelta.Stepped.DeltaStep`: the delta to the previous step and the ticks it took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeltaStep(pub Vector3<i16>, pub VarInt);

/// Vanilla `PositionStep`: a position and the ticks since the previous step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionStep(pub Vector3<f64>, pub VarInt);

/// Moves an entity along steps: entity id, steps, start immediately, on ground.
pub struct CMoveEntityPosSteps<'a>(pub VarInt, pub &'a [DeltaStep], pub bool, pub bool);

/// [`CMoveEntityPosSteps`] with a rotation: entity id, steps, start immediately, yaw, pitch,
/// on ground.
pub struct CMoveEntityPosRotSteps<'a>(
    pub VarInt,
    pub &'a [DeltaStep],
    pub bool,
    pub u8,
    pub u8,
    pub bool,
);

/// Position sync along steps: entity id, steps, start immediately, yaw, pitch, head yaw,
/// on ground.
pub struct CEntityPositionSyncSteps<'a>(
    pub VarInt,
    pub &'a [PositionStep],
    pub bool,
    pub f32,
    pub f32,
    pub f32,
    pub bool,
);

/// Vanilla `PositionPath.Type.STEPPED`.
const STEPPED_PATH: VarInt = VarInt(1);

/// 26.3 has no `startImmediately`.
fn write_start_immediately(
    mut write: impl std::io::Write,
    start_immediately: bool,
    version: &JavaMinecraftVersion,
) -> Result<(), WritingError> {
    if *version >= JavaMinecraftVersion::V_26_4 {
        write.write_bool(start_immediately)?;
    }
    Ok(())
}

/// Vanilla `ClientboundMoveEntityPacket.packProperties` and `VecDelta.write`.
fn write_delta_steps(
    mut write: impl std::io::Write,
    steps: &[DeltaStep],
    start_immediately: bool,
    on_ground: bool,
    version: &JavaMinecraftVersion,
) -> Result<(), WritingError> {
    write.write_var_int(&VarInt(i32::from(on_ground) | ((steps.len() as i32) << 1)))?;
    write_start_immediately(&mut write, start_immediately, version)?;
    for DeltaStep(delta, ticks) in steps {
        write.write_var_int(ticks)?;
        write.write_i16_be(delta.x)?;
        write.write_i16_be(delta.y)?;
        write.write_i16_be(delta.z)?;
    }
    Ok(())
}

impl MultiVersionJavaPacket for CMoveEntityPosSteps<'_> {
    fn to_id(version: JavaMinecraftVersion) -> i32 {
        MOVE_ENTITY_POS.to_id(version)
    }
}

impl ClientPacket for CMoveEntityPosSteps<'_> {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        let Self(entity_id, steps, start_immediately, on_ground) = self;
        write.write_var_int(entity_id)?;
        write_delta_steps(&mut write, steps, *start_immediately, *on_ground, version)
    }
}

impl MultiVersionJavaPacket for CMoveEntityPosRotSteps<'_> {
    fn to_id(version: JavaMinecraftVersion) -> i32 {
        MOVE_ENTITY_POS_ROT.to_id(version)
    }
}

impl ClientPacket for CMoveEntityPosRotSteps<'_> {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        let Self(entity_id, steps, start_immediately, yaw, pitch, on_ground) = self;
        write.write_var_int(entity_id)?;
        write_delta_steps(&mut write, steps, *start_immediately, *on_ground, version)?;
        write.write_u8(*yaw)?;
        write.write_u8(*pitch)
    }
}

impl MultiVersionJavaPacket for CEntityPositionSyncSteps<'_> {
    fn to_id(version: JavaMinecraftVersion) -> i32 {
        ENTITY_POSITION_SYNC.to_id(version)
    }
}

impl ClientPacket for CEntityPositionSyncSteps<'_> {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        let Self(entity_id, steps, start_immediately, yaw, pitch, head_yaw, on_ground) = self;
        write.write_var_int(entity_id)?;
        write.write_var_int(&STEPPED_PATH)?;
        write.write_var_int(&VarInt(steps.len() as i32))?;
        for PositionStep(position, ticks) in *steps {
            write.write_f64_be(position.x)?;
            write.write_f64_be(position.y)?;
            write.write_f64_be(position.z)?;
            write.write_var_int(ticks)?;
        }
        write_start_immediately(&mut write, *start_immediately, version)?;
        write.write_f32_be(*yaw)?;
        write.write_f32_be(*pitch)?;
        if *version >= JavaMinecraftVersion::V_26_4 {
            write.write_f32_be(*head_yaw)?;
        }
        write.write_bool(*on_ground)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Byte layout of vanilla `ClientboundMoveEntityPacket.PosRot` with a `VecDelta.Stepped`.
    #[test]
    fn stepped_move_matches_vanilla_layout() -> Result<(), WritingError> {
        let steps = [
            DeltaStep(Vector3::new(1, 2, 3), VarInt(1)),
            DeltaStep(Vector3::new(-1, 0, 256), VarInt(2)),
        ];
        let packet = CMoveEntityPosRotSteps(VarInt(9), &steps, true, 64, 200, true);
        let steps: [u8; 14] = [1, 0, 1, 0, 2, 0, 3, 2, 255, 255, 0, 0, 1, 0];

        let mut v26_4 = Vec::new();
        packet.write_packet_data(&mut v26_4, &JavaMinecraftVersion::V_26_4)?;
        assert_eq!(v26_4, [&[9, 5, 1], &steps[..], &[64, 200]].concat());

        let mut v26_3 = Vec::new();
        packet.write_packet_data(&mut v26_3, &JavaMinecraftVersion::V_26_3)?;
        assert_eq!(v26_3, [&[9, 5], &steps[..], &[64, 200]].concat());
        Ok(())
    }
}
