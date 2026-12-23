//! Translates packets between the current Java protocol and the one of an older client.

pub mod legacy;
pub mod packet;
#[cfg(test)]
mod reference;
pub mod remap;
pub mod tag;
pub mod translate;

use pumpkin_data::{item_stack::ItemStack, packet::CURRENT_MC_VERSION};
use pumpkin_protocol::{ConnectionState, ser::WritingError};
use pumpkin_util::version::JavaMinecraftVersion;

use crate::legacy::ids;
use crate::packet::shares_current_layouts;
use crate::packet::translator::PacketTranslator;
use crate::translate::{chunk, entity_data, inventory, item, tags};

/// A packet id and its payload.
pub type Packet = (i32, Vec<u8>);

/// Whether packets of a client on `version` can and must be translated.
#[must_use]
pub fn translates(version: JavaMinecraftVersion) -> bool {
    version != CURRENT_MC_VERSION && legacy::KNOWN_VERSIONS.contains(&version)
}

/// Translates a clientbound play packet for the client `viewer`.
/// `None` when the client has no such packet; otherwise extra packets follow the first.
#[must_use]
pub fn play_to_client(
    viewer: u64,
    packet_id: i32,
    payload: &[u8],
    version: JavaMinecraftVersion,
) -> Option<(Packet, Vec<Packet>)> {
    if shares_current_layouts(version) {
        return Some(((packet_id, payload.to_vec()), Vec::new()));
    }
    let viewer = u128::from(viewer);
    let is_join = packet_id == ids::clientbound::play::LOGIN.current();
    if is_join {
        entity_data::join_viewer(viewer);
    }
    let translated = entity_data::for_viewer(viewer, || {
        PacketTranslator::translate_outgoing_packet(packet_id, payload, version)
    })?;

    let mut extras = Vec::new();
    let mut add = |id, payload: Option<Vec<u8>>| {
        if let Some(payload) = payload
            && let Some(id) = PacketTranslator::translate_clientbound_packet_id(id, version)
        {
            extras.push((id, payload));
        }
    };
    if is_join {
        add(
            ids::clientbound::play::UPDATE_TAGS.current(),
            tags::join_tags(version),
        );
    }
    // Versions below 1.18 want light as its own packet
    if packet_id == ids::clientbound::play::LEVEL_CHUNK_WITH_LIGHT.current() {
        add(
            ids::clientbound::play::LIGHT_UPDATE.current(),
            chunk::light_from_current(payload, version),
        );
    }
    Some((translated, extras))
}

/// Translates a serverbound play packet; `None` when the server has no such packet.
/// `rotation` is the player's yaw and pitch, only read for packets that lack them.
#[must_use]
pub fn play_to_server(
    packet_id: i32,
    payload: &[u8],
    version: JavaMinecraftVersion,
    rotation: impl FnOnce() -> (f32, f32),
) -> Option<Packet> {
    PacketTranslator::translate_incoming_packet(packet_id, payload, version, rotation)
}

/// Translates a clientbound packet of a state before play.
#[must_use]
pub fn connection_to_client(
    state: ConnectionState,
    packet_id: i32,
    payload: &[u8],
    version: JavaMinecraftVersion,
) -> Option<Packet> {
    PacketTranslator::translate_connection_outgoing(state, packet_id, payload, version)
}

/// Translates a serverbound packet of a state before play.
#[must_use]
pub fn connection_to_server(
    state: ConnectionState,
    packet_id: i32,
    payload: &[u8],
    version: JavaMinecraftVersion,
) -> Option<Packet> {
    if shares_current_layouts(version) {
        return Some((packet_id, payload.to_vec()));
    }
    PacketTranslator::translate_connection_incoming(state, packet_id, payload, version)
}

/// The registry id a client on `version` has for a current item id.
#[must_use]
pub fn item_id_to_client(id: u16, version: JavaMinecraftVersion) -> u16 {
    remap::item_id_remap::remap_item_id_for_version(id, version)
}

/// Writes a stack the way a client on `version` reads it.
pub fn write_item_to_client(
    stack: &ItemStack,
    version: JavaMinecraftVersion,
    out: &mut Vec<u8>,
) -> Result<(), WritingError> {
    item::write_item_for_version(stack, version, out)
}

/// Reads a stack a client on `version` wrote. `None` when it is malformed or not convertible.
#[must_use]
pub fn read_item_from_client(read: &mut &[u8], version: JavaMinecraftVersion) -> Option<ItemStack> {
    inventory::read_item_from_version(read, version)
}

/// Drops the translation state of a client that left.
pub fn forget_client(viewer: u64) {
    entity_data::forget_viewer(u128::from(viewer));
}
