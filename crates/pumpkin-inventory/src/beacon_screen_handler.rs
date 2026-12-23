use std::{any::Any, sync::Arc};

use crate::inventory::Inventory;
use pumpkin_data::{item_stack::ItemStack, screen::WindowType, tag, tag::Taggable};

use crate::{
    player::player_inventory::PlayerInventory,
    screen_handler::{
        InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerListener,
        ScreenProperty,
    },
    slot::{NormalSlot, Slot},
    window_property::PropertyDelegate,
};

/// Creates a beacon container screen handler.
///
/// Beacons feature a single payment slot and a specialized UI for selecting status effects.
pub fn create_beacon_handler(
    sync_id: u8,
    player_inventory: &Arc<PlayerInventory>,
    inventory: Arc<dyn Inventory>,
    data: Option<Arc<dyn PropertyDelegate>>,
) -> BeaconScreenHandler {
    BeaconScreenHandler::new(sync_id, player_inventory, inventory, data)
}

/// Vanilla `BeaconMenu.PaymentSlot`: holds a single payment item.
struct BeaconPaymentSlot(NormalSlot);

impl Slot for BeaconPaymentSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        self.0.get_inventory()
    }

    fn get_index(&self) -> usize {
        self.0.get_index()
    }

    fn set_id(&self, id: usize) {
        self.0.set_id(id);
    }

    fn can_insert(&self, stack: &ItemStack) -> bool {
        stack
            .item
            .has_tag(&tag::Item::MINECRAFT_BEACON_PAYMENT_ITEMS)
    }

    fn get_max_item_count(&self) -> u8 {
        1
    }

    fn mark_dirty(&self) {
        self.0.mark_dirty();
    }
}

struct BeaconScreenListener;

impl ScreenHandlerListener for BeaconScreenListener {
    fn on_property_update(
        &self,
        screen_handler: &ScreenHandlerBehaviour,
        property: u8,
        value: i32,
    ) {
        if let Some(sync_handler) = screen_handler.sync_handler.as_ref() {
            sync_handler.update_property(screen_handler, i32::from(property), value);
        }
    }
}

/// Screen handler specifically for Beacon blocks.
pub struct BeaconScreenHandler {
    /// The beacon's inventory (contains exactly 1 slot for payment).
    pub inventory: Arc<dyn Inventory>,
    /// Core screen handler behavior (slots, sync ID, listeners).
    behaviour: ScreenHandlerBehaviour,
}

impl BeaconScreenHandler {
    /// Creates a new beacon screen handler.
    fn new(
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        inventory: Arc<dyn Inventory>,
        data: Option<Arc<dyn PropertyDelegate>>,
    ) -> Self {
        let mut handler = Self {
            inventory,
            behaviour: ScreenHandlerBehaviour::new(sync_id, Some(WindowType::Beacon)),
        };

        handler.inventory.on_open();

        // Add the single payment slot for the beacon (slot 0)
        handler.add_slot(Arc::new(BeaconPaymentSlot(NormalSlot::new(
            handler.inventory.clone(),
            0,
        ))));

        // Add the player's inventory slots (27 slots + 9 hotbar)
        let player_inventory_arc: Arc<dyn Inventory> = player_inventory.clone();
        handler.add_player_slots(&player_inventory_arc);

        // Vanilla `BeaconMenu.addDataSlots`: levels, primary and secondary effect.
        if let Some(data) = data {
            for i in 0..data.get_properties_size() {
                handler.add_property(ScreenProperty::new(data.clone(), i as u8));
            }
            handler.add_listener(Arc::new(BeaconScreenListener));
        }

        handler
    }
}

impl ScreenHandler for BeaconScreenHandler {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }

    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn on_closed(&mut self, player: &dyn InventoryPlayer) {
        self.default_on_closed(player);
        let payment = self.inventory.remove_stack(0);
        if !payment.is_empty() {
            player.drop_item(payment, false);
        }
        self.inventory.on_close();
    }

    /// Quick move logic specifically for the beacon UI.
    ///
    /// - From beacon payment slot (0): Move to player inventory
    /// - From player inventory (1+): A single payment item moves to the free payment slot,
    ///   anything else between the main inventory and the hotbar
    fn quick_move(&mut self, player: &dyn InventoryPlayer, slot_index: i32) -> ItemStack {
        let mut stack_left = ItemStack::EMPTY.clone();
        let slot = self.get_behaviour().slots[slot_index as usize].clone();

        if slot.has_stack() {
            let mut slot_stack = slot.get_stack();
            stack_left = slot_stack.clone();
            let payment_slot = self.get_behaviour().slots[0].clone();

            if slot_index == 0 {
                if !self.insert_item(&mut slot_stack, 1, 37, true) {
                    return ItemStack::EMPTY.clone();
                }

                slot.on_quick_move_crafted(slot_stack.clone(), stack_left.clone());
            } else if !payment_slot.has_stack()
                && payment_slot.can_insert(&slot_stack)
                && slot_stack.item_count == 1
            {
                if !self.insert_item(&mut slot_stack, 0, 1, false) {
                    return ItemStack::EMPTY.clone();
                }
            } else if (1..28).contains(&slot_index) {
                if !self.insert_item(&mut slot_stack, 28, 37, false) {
                    return ItemStack::EMPTY.clone();
                }
            } else if !self.insert_item(&mut slot_stack, 1, 28, false) {
                return ItemStack::EMPTY.clone();
            }

            if slot_stack.is_empty() {
                slot.set_stack(ItemStack::EMPTY.clone());
            } else {
                slot.set_stack(slot_stack.clone());
            }

            if slot_stack.item_count == stack_left.item_count {
                return ItemStack::EMPTY.clone();
            }

            slot.on_take_item(player, &slot_stack);
        }

        stack_left
    }
}
