use super::BlockEntity;
use super::vibration::PendingVibration;
use crate::block::blocks::redstone::sculk_sensor::SculkSensorBlock;
use crate::world::World;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::position::BlockPos;
use std::sync::{Arc, Mutex};

pub struct CalibratedSculkSensorBlockEntity {
    pub position: BlockPos,
    pub last_vibration_frequency: Mutex<i32>,
    pub vibration: PendingVibration,
}

impl BlockEntity for CalibratedSculkSensorBlockEntity {
    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn from_nbt(nbt: &pumpkin_nbt::compound::NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let last_vibration_frequency = nbt.get_int("last_vibration_frequency").unwrap_or(0);
        Self {
            position,
            last_vibration_frequency: Mutex::new(last_vibration_frequency),
            vibration: PendingVibration::default(),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        if let Ok(freq) = self.last_vibration_frequency.lock() {
            nbt.put_int("last_vibration_frequency", *freq);
        }
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        nbt.put_int(
            "last_vibration_frequency",
            *self.last_vibration_frequency.try_lock().ok()?,
        );
        Some(nbt)
    }

    fn tick(&self, world: &Arc<World>) {
        if let Some((distance, frequency)) = self.vibration.tick(world, &self.position) {
            SculkSensorBlock::hear_arrived(world, &self.position, distance, frequency);
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl CalibratedSculkSensorBlockEntity {
    pub const ID: &'static str = "minecraft:calibrated_sculk_sensor";
    #[must_use]
    pub fn new(position: BlockPos) -> Self {
        Self {
            position,
            last_vibration_frequency: Mutex::new(0),
            vibration: PendingVibration::default(),
        }
    }
}
