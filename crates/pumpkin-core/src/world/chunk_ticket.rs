use std::sync::{Arc, PoisonError};

use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::{chunk_system::ChunkLoading, level::Level};

/// Keeps one chunk loaded until it is dropped.
pub(crate) struct ChunkTicket {
    pub(crate) level: Arc<Level>,
    pub(crate) chunk: Vector2<i32>,
}

impl ChunkTicket {
    pub(crate) fn new(level: Arc<Level>, chunk: Vector2<i32>) -> Self {
        let mut loading = level
            .chunk_loading
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loading.add_ticket(chunk, ChunkLoading::FULL_CHUNK_LEVEL);
        loading.send_change();
        drop(loading);
        Self { level, chunk }
    }
}

impl Drop for ChunkTicket {
    fn drop(&mut self) {
        let mut loading = self
            .level
            .chunk_loading
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loading.remove_ticket(self.chunk, ChunkLoading::FULL_CHUNK_LEVEL);
        loading.send_change();
    }
}
