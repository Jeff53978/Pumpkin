use crate::entity::player::Player;
use pumpkin_macros::{Event, cancellable};
use std::sync::Arc;

/// A plain left or right click on a slot.
#[derive(Clone, Copy)]
pub struct InventoryPickup {
    pub sync_id: u8,
    pub slot: u32,
    /// Whether it is a right click.
    pub secondary: bool,
}

/// Base event triggered during inventory interaction.
#[cancellable]
#[derive(Event, Clone)]
pub struct InventoryInteractEvent {
    /// The player interacting with the inventory.
    pub player: Arc<Player>,
    /// The plain click this interaction is, if it is one. A drag over a single slot is one too.
    pub pickup: Option<InventoryPickup>,
    /// Whether a plugin did the click itself. The server then only corrects what the client
    /// predicted differently.
    pub handled: bool,
}

impl InventoryInteractEvent {
    #[must_use]
    pub const fn new(player: Arc<Player>) -> Self {
        Self {
            player,
            pickup: None,
            handled: false,
            cancelled: false,
        }
    }
}
