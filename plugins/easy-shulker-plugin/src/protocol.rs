//! Payloads of the Item Interactions mod, which Easy Shulker Boxes is built on.

use pumpkin_plugin_api::{ItemStack, JavaPlayer, Player};

/// Registered by every client that has the mod.
pub const HANDSHAKE: &str = "iteminteractions:handshake";
pub const CONTROL_SCHEME: &str = "iteminteractions:main/0";
pub const SELECTED_ITEM: &str = "iteminteractions:main/1";
const ENDER_CHEST_CONTENT: &str = "iteminteractions:main/2";
const ENDER_CHEST_SLOT: &str = "iteminteractions:main/3";
pub const CREATIVE_ENDER_CHEST: &str = "iteminteractions:main/4";
const ITEM_STORAGES: &str = "iteminteractions:main/5";

pub const REGISTER: &str = "minecraft:register";

pub const STORAGE_SIZE: usize = 27;
pub const NO_SELECTED_ITEM: i32 = -1;

pub const ENDER_CHEST: &str = "minecraft:ender_chest";

/// Dye names of the colored shulker boxes, which are also the background colors of their tooltip.
const COLORS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

/// Ids in the mod's storage type registry, in registration order.
const CONTAINER_STORAGE: i32 = 1;
const ENDER_CHEST_STORAGE: i32 = 2;

const TAG_END: u8 = 0;
const TAG_INT: u8 = 3;
const TAG_STRING: u8 = 8;
const TAG_COMPOUND: u8 = 10;

/// How a player's client handles clicks.
#[derive(Clone, Copy, Default)]
pub struct ControlScheme {
    pub move_single_item: bool,
    /// Left click inserts and right click removes, instead of right click for both.
    pub split_input: bool,
}

pub fn read_control_scheme(mut data: &[u8]) -> Option<ControlScheme> {
    let move_single_item = read_bool(&mut data)?;
    // SPLIT_INPUT comes first and unknown values fall back to it
    let split_input = read_var_int(&mut data)? != 1;
    Some(ControlScheme {
        move_single_item,
        split_input,
    })
}

/// The newly selected item, or `None` when the message changes nothing. The slot in it only tells
/// which item the client points at, and the selection is kept per player.
pub fn read_selected_item(mut data: &[u8]) -> Option<i32> {
    read_var_int(&mut data)?;
    let selected = read_var_int(&mut data)?;
    let slot_clicked = read_bool(&mut data)?;
    (selected >= NO_SELECTED_ITEM && !slot_clicked).then_some(selected)
}

pub fn read_ender_chest(java: &JavaPlayer, mut data: &[u8]) -> Option<Vec<Option<ItemStack>>> {
    let count = usize::try_from(read_var_int(&mut data)?).ok()?;
    if count > STORAGE_SIZE {
        return None;
    }
    let stacks = java.decode_item_stacks(data, STORAGE_SIZE as u32)?;
    (stacks.len() == count).then_some(stacks)
}

pub async fn send_channels(java: &JavaPlayer) {
    let channels = [
        HANDSHAKE,
        CONTROL_SCHEME,
        SELECTED_ITEM,
        CREATIVE_ENDER_CHEST,
    ];
    java.send_custom_payload(REGISTER.to_string(), channels.join("\0").into_bytes())
        .await;
}

pub async fn send_item_storages(java: &JavaPlayer) {
    let mut entries = Vec::new();
    let mut count = 0;
    let mut add = |item: &str, storage: i32, settings: &[u8]| {
        if let Some(id) = java.get_item_id(item) {
            write_var_int(&mut entries, i32::from(id));
            write_var_int(&mut entries, storage);
            entries.push(TAG_COMPOUND);
            entries.extend_from_slice(settings);
            entries.push(TAG_END);
            count += 1;
        }
    };
    add(
        "minecraft:shulker_box",
        CONTAINER_STORAGE,
        &container_settings(None),
    );
    for color in COLORS {
        add(
            &format!("minecraft:{color}_shulker_box"),
            CONTAINER_STORAGE,
            &container_settings(Some(color)),
        );
    }
    add(ENDER_CHEST, ENDER_CHEST_STORAGE, &[]);

    let mut data = Vec::new();
    write_var_int(&mut data, count);
    data.append(&mut entries);
    java.send_custom_payload(ITEM_STORAGES.to_string(), data)
        .await;
}

fn container_settings(color: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in [("inventory_width", 9), ("inventory_height", 3)] {
        out.push(TAG_INT);
        write_nbt_string(&mut out, name);
        out.extend_from_slice(&i32::to_be_bytes(value));
    }
    let settings = [
        ("interaction_permissions", "always"),
        ("equipment_slots", "any"),
    ];
    for (name, value) in settings
        .into_iter()
        .chain(color.map(|color| ("background_color", color)))
    {
        out.push(TAG_STRING);
        write_nbt_string(&mut out, name);
        write_nbt_string(&mut out, value);
    }
    out
}

/// The player's ender chest, every slot in the format of the client. `None` when a stack has no
/// form the client can read.
pub async fn encode_ender_chest(player: &Player, java: &JavaPlayer) -> Option<Vec<Vec<u8>>> {
    let mut slots = Vec::with_capacity(STORAGE_SIZE);
    for slot in 0..STORAGE_SIZE as u8 {
        let item = player.get_ender_chest_item(slot);
        slots.push(java.encode_item_stack(item).await.ok()?);
    }
    Some(slots)
}

pub async fn send_ender_chest(java: &JavaPlayer, slots: &[Vec<u8>]) {
    let mut data = Vec::new();
    write_var_int(&mut data, STORAGE_SIZE as i32);
    data.extend(slots.iter().flatten());
    java.send_custom_payload(ENDER_CHEST_CONTENT.to_string(), data)
        .await;
}

pub async fn send_ender_chest_slot(java: &JavaPlayer, slot: usize, item: &[u8]) {
    let mut data = (slot as u16).to_be_bytes().to_vec();
    data.extend_from_slice(item);
    java.send_custom_payload(ENDER_CHEST_SLOT.to_string(), data)
        .await;
}

fn write_nbt_string(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn write_var_int(out: &mut Vec<u8>, value: i32) {
    let mut value = value as u32;
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn read_var_int(data: &mut &[u8]) -> Option<i32> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
        let (&byte, rest) = data.split_first()?;
        *data = rest;
        value |= u32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(value as i32);
        }
    }
    None
}

fn read_bool(data: &mut &[u8]) -> Option<bool> {
    let (&byte, rest) = data.split_first()?;
    *data = rest;
    Some(byte != 0)
}
