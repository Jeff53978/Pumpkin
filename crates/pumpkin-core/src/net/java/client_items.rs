//! Items in the format of a client's own version, for packets that are not translated.

use std::borrow::Cow;

use pumpkin_data::item_stack::ItemStack;
use pumpkin_java_multiversion::{
    item_id_to_client, read_item_from_client, translates, write_item_to_client,
};
use pumpkin_protocol::{codec::item_stack_seralizer::ItemStackSerializer, ser::WritingError};

use super::JavaClient;

impl JavaClient {
    /// The registry id this client has for a current item id.
    #[must_use]
    pub fn client_item_id(&self, id: u16) -> u16 {
        let version = self.version.load();
        if translates(version) {
            item_id_to_client(id, version)
        } else {
            id
        }
    }

    /// Writes a stack as this client reads an optional `ItemStack`.
    pub fn encode_item(&self, stack: &ItemStack) -> Result<Vec<u8>, WritingError> {
        let version = self.version.load();
        let mut out = Vec::new();
        if translates(version) {
            write_item_to_client(stack, version, &mut out)?;
        } else {
            ItemStackSerializer(Cow::Borrowed(stack)).write_with_version(&mut out, &version)?;
        }
        Ok(out)
    }

    /// Reads an optional `ItemStack` this client wrote. `None` when it is malformed.
    #[must_use]
    pub fn decode_item(&self, read: &mut &[u8]) -> Option<ItemStack> {
        let version = self.version.load();
        let stack = if translates(version) {
            read_item_from_client(read, version)?
        } else {
            ItemStackSerializer::read(read).ok()?.to_stack()
        };
        (stack.item_count <= stack.get_max_stack_size()).then_some(stack)
    }
}
