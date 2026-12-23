use std::io::Write;

use crate::ser::NetworkWriteExt;
use crate::{ClientPacket, VarInt, WritingError};
use pumpkin_data::packet::clientbound::play::WAYPOINT;
use pumpkin_macros::java_packet;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::version::JavaMinecraftVersion;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum WaypointOperation {
    Track = 0,
    Untrack = 1,
    Update = 2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WaypointTarget {
    Position(BlockPos),
    Chunk {
        x: i32,
        z: i32,
    },
    /// The direction from the source to the receiver in radians.
    Azimuth(f32),
    Empty,
}

/// Vanilla `Waypoint.Icon`. Without a color the client derives one from the identifier.
#[derive(Clone, Copy, Debug, Default)]
pub struct WaypointIcon<'a> {
    pub style: Option<&'a str>,
    pub color: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct TrackedWaypoint<'a> {
    pub identifier: Uuid,
    pub icon: Option<WaypointIcon<'a>>,
    pub target: WaypointTarget,
}

impl TrackedWaypoint<'_> {
    #[must_use]
    pub const fn empty(identifier: Uuid) -> Self {
        Self {
            identifier,
            icon: None,
            target: WaypointTarget::Empty,
        }
    }

    #[must_use]
    pub const fn set_position(
        identifier: Uuid,
        icon: Option<WaypointIcon<'_>>,
        position: BlockPos,
    ) -> TrackedWaypoint<'_> {
        TrackedWaypoint {
            identifier,
            icon,
            target: WaypointTarget::Position(position),
        }
    }
}

/// Syncs tracked waypoints (`ClientboundTrackedWaypointPacket`) to client.
#[java_packet(WAYPOINT)]
pub struct CWaypoint<'a> {
    pub operation: WaypointOperation,
    pub waypoint: TrackedWaypoint<'a>,
}

impl<'a> CWaypoint<'a> {
    #[must_use]
    pub const fn new(operation: WaypointOperation, waypoint: TrackedWaypoint<'a>) -> Self {
        Self {
            operation,
            waypoint,
        }
    }

    #[must_use]
    pub const fn remove(identifier: Uuid) -> Self {
        Self {
            operation: WaypointOperation::Untrack,
            waypoint: TrackedWaypoint::empty(identifier),
        }
    }

    #[must_use]
    pub const fn add_position(
        identifier: Uuid,
        icon: Option<WaypointIcon<'a>>,
        position: BlockPos,
    ) -> Self {
        Self {
            operation: WaypointOperation::Track,
            waypoint: TrackedWaypoint::set_position(identifier, icon, position),
        }
    }

    #[must_use]
    pub const fn update_position(
        identifier: Uuid,
        icon: Option<WaypointIcon<'a>>,
        position: BlockPos,
    ) -> Self {
        Self {
            operation: WaypointOperation::Update,
            waypoint: TrackedWaypoint::set_position(identifier, icon, position),
        }
    }
}

impl ClientPacket for CWaypoint<'_> {
    fn write_packet_data(
        &self,
        mut write: impl Write,
        _version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        // 1. Operation (TRACK = 0, UNTRACK = 1, UPDATE = 2)
        write.write_var_int(&VarInt(self.operation as i32))?;

        // 2. TrackedWaypoint identifier: `Either<UUID, String>`, true for the UUID
        write.write_bool(true)?;
        write.write_uuid(&self.waypoint.identifier)?;

        // 3. Waypoint icon: style, then an optional color of three bytes
        let icon = self.waypoint.icon.unwrap_or_default();
        let style = icon.style.unwrap_or("default");
        if style.contains(':') {
            write.write_string(style)?;
        } else {
            write.write_string(&format!("minecraft:{style}"))?;
        }
        write.write_bool(icon.color.is_some())?;
        if let Some(color) = icon.color {
            let [_, red, green, blue] = color.to_be_bytes();
            for channel in [red, green, blue] {
                write.write_u8(channel)?;
            }
        }

        // 4. Waypoint target: type, then its contents
        match self.waypoint.target {
            WaypointTarget::Empty => write.write_var_int(&VarInt(0))?,
            WaypointTarget::Position(pos) => {
                write.write_var_int(&VarInt(1))?;
                write.write_var_int(&VarInt(pos.0.x))?;
                write.write_var_int(&VarInt(pos.0.y))?;
                write.write_var_int(&VarInt(pos.0.z))?;
            }
            WaypointTarget::Chunk { x, z } => {
                write.write_var_int(&VarInt(2))?;
                write.write_var_int(&VarInt(x))?;
                write.write_var_int(&VarInt(z))?;
            }
            WaypointTarget::Azimuth(angle) => {
                write.write_var_int(&VarInt(3))?;
                write.write_f32_be(angle)?;
            }
        }

        Ok(())
    }
}
