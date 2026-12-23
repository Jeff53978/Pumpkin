//! The clicks of the Item Interactions mod: moving items in and out of a storage item without
//! opening it. The client runs the same steps, so both must end up with the same result.

use std::rc::Rc;

use pumpkin_plugin_api::{
    ItemStack, PlayerInventory,
    events::InventoryPickup,
    inventory_wit::{ScreenSlot, StackChange},
};

use crate::protocol::{ControlScheme, ENDER_CHEST, NO_SELECTED_ITEM, STORAGE_SIZE};

const SHULKER_BOXES: &str = "minecraft:shulker_boxes";
const BUNDLES: &str = "minecraft:bundles";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClickSound {
    Insert,
    InsertFail,
    Remove,
}

pub struct ClickResult {
    pub sound: Option<ClickSound>,
    pub selected_item: i32,
    pub used_ender_chest: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StorageKind {
    ShulkerBox,
    EnderChest,
}

/// Changing `count` leaves the server's stack alone until the whole click is committed.
#[derive(Clone)]
struct Stack {
    item: Rc<ItemStack>,
    key: Rc<str>,
    count: u8,
    max_count: u8,
}

impl Stack {
    async fn load(item: ItemStack) -> Self {
        Self {
            key: item.get_registry_key().await.into(),
            count: item.get_count().await,
            max_count: item.get_max_count().await,
            item: Rc::new(item),
        }
    }

    async fn build(&self) -> ItemStack {
        self.item.with_count(self.count).await
    }

    fn with_count(&self, count: u8) -> Option<Self> {
        (count > 0).then(|| Self {
            count,
            ..self.clone()
        })
    }

    async fn is_same_item(&self, other: &Self) -> bool {
        if self.key != other.key {
            return false;
        }
        self.item.is_similar(other.build().await).await
    }

    /// The server names items without their namespace.
    fn is_ender_chest(&self) -> bool {
        let name = self.key.strip_prefix("minecraft:").unwrap_or(&self.key);
        ENDER_CHEST.strip_prefix("minecraft:") == Some(name)
    }

    async fn has_tag(&self, tag: &str) -> bool {
        self.item.has_tag(tag.to_string()).await
    }

    async fn storage_kind(&self) -> Option<StorageKind> {
        if self.count != 1 {
            None
        } else if self.is_ender_chest() {
            Some(StorageKind::EnderChest)
        } else if self.has_tag(SHULKER_BOXES).await {
            Some(StorageKind::ShulkerBox)
        } else {
            None
        }
    }
}

type Slots = Vec<Option<Stack>>;

async fn load_slots(items: Vec<Option<ItemStack>>) -> Slots {
    let mut slots = Vec::with_capacity(items.len().max(STORAGE_SIZE));
    for item in items {
        slots.push(match item {
            Some(item) => Some(Stack::load(item).await),
            None => None,
        });
    }
    if slots.len() < STORAGE_SIZE {
        slots.resize_with(STORAGE_SIZE, || None);
    }
    slots
}

async fn build(stack: Option<&Stack>) -> Option<ItemStack> {
    match stack {
        Some(stack) => Some(stack.build().await),
        None => None,
    }
}

async fn change(expected: Option<&Stack>, item: Option<&Stack>) -> StackChange {
    StackChange {
        expected: build(expected).await,
        item: build(item).await,
    }
}

fn count(stack: Option<&Stack>) -> u32 {
    stack.map_or(0, |stack| u32::from(stack.count))
}

/// Everything a click can touch. It is only written back as a whole, by [`Click::commit`].
#[derive(Clone)]
struct State {
    slot: Option<Stack>,
    cursor: Option<Stack>,
    /// Contents of the storage in use.
    contents: Slots,
    selected_item: i32,
}

pub struct Click<'a> {
    inventory: &'a PlayerInventory,
    pickup: InventoryPickup,
    scheme: ControlScheme,
    can_take: bool,
    allow_modification: bool,
    ender_chest_slot: Option<usize>,
    slot: Option<Stack>,
    cursor: Option<Stack>,
    selected_item: i32,
}

impl<'a> Click<'a> {
    pub async fn load(
        inventory: &'a PlayerInventory,
        pickup: InventoryPickup,
        scheme: ControlScheme,
        selected_item: i32,
    ) -> Option<Self> {
        let ScreenSlot {
            item,
            cursor,
            can_take,
            allow_modification,
            ender_chest_slot,
        } = inventory.get_screen_slot(pickup.sync_id, pickup.slot)?;
        Some(Self {
            inventory,
            pickup,
            scheme,
            can_take,
            allow_modification,
            ender_chest_slot: ender_chest_slot.map(|slot| slot as usize),
            slot: build_stack(item).await,
            cursor: build_stack(cursor).await,
            selected_item,
        })
    }

    pub fn touches_ender_chest(&self) -> bool {
        [&self.slot, &self.cursor]
            .into_iter()
            .flatten()
            .any(Stack::is_ender_chest)
    }

    /// `None` leaves the click to the server.
    pub async fn run(
        &self,
        ender_chest: impl Fn() -> Vec<Option<ItemStack>>,
    ) -> Option<ClickResult> {
        let cursor_kind = kind_of(self.cursor.as_ref()).await;
        let slot_kind = kind_of(self.slot.as_ref()).await;

        if let Some(kind) = cursor_kind {
            let before = self.state(kind, self.cursor.as_ref()?, &ender_chest).await;
            if let Some(result) = self.stacked_on_other(kind, before).await {
                return Some(result);
            }
        }
        if let Some(kind) = slot_kind {
            let before = self.state(kind, self.slot.as_ref()?, &ender_chest).await;
            if let Some(result) = self.other_stacked_on_me(kind, before).await {
                return Some(result);
            }
        }
        if cursor_kind.is_some() || slot_kind.is_some() {
            return self.swap_with_bundle().await;
        }
        None
    }

    fn is_single_mode(&self) -> bool {
        self.scheme.move_single_item
    }

    fn is_split(&self) -> bool {
        self.scheme.move_single_item || self.scheme.split_input
    }

    fn inserts(&self) -> bool {
        self.pickup.secondary != self.is_split()
    }

    fn removes(&self) -> bool {
        self.pickup.secondary
    }

    async fn state(
        &self,
        kind: StorageKind,
        storage: &Stack,
        ender_chest: impl Fn() -> Vec<Option<ItemStack>>,
    ) -> State {
        let items = match kind {
            StorageKind::ShulkerBox => storage
                .item
                .get_container_contents()
                .await
                .unwrap_or_default(),
            StorageKind::EnderChest => ender_chest(),
        };
        State {
            slot: self.slot.clone(),
            cursor: self.cursor.clone(),
            contents: load_slots(items).await,
            selected_item: self.selected_item,
        }
    }

    /// The index in the storage of the clicked slot, for an ender chest item used inside the open
    /// ender chest.
    fn shared_slot(&self, kind: StorageKind) -> Option<usize> {
        self.ender_chest_slot
            .filter(|slot| kind == StorageKind::EnderChest && *slot < STORAGE_SIZE)
    }

    /// The storage is on the cursor.
    async fn stacked_on_other(&self, kind: StorageKind, before: State) -> Option<ClickResult> {
        let single = self.is_single_mode();
        let shared = self.shared_slot(kind);
        let mut after = before.clone();
        if self.removes() && (before.slot.is_none() || single) {
            let removed = remove_one(&mut after, before.slot.as_ref(), single).await;
            let Some((removed, from)) = removed else {
                return Some(self.unchanged(kind, None));
            };
            let space = self
                .inventory
                .get_screen_slot_space(self.pickup.sync_id, self.pickup.slot, removed.build().await)
                .await;
            let placed = removed.count.min(space);
            if placed > 0 {
                let current = match shared {
                    Some(index) => count(after.contents[index].as_ref()),
                    None => count(after.slot.as_ref()),
                } as u8;
                let stack = removed.with_count(current.saturating_add(placed));
                if let Some(index) = shared {
                    after.contents[index] = stack;
                } else {
                    after.slot = stack;
                }
            }
            if let Some(rest) = removed.with_count(removed.count - placed) {
                try_insert(&mut after, kind, &rest, from, single).await;
            }
            let sound = (!single).then_some(ClickSound::Remove);
            Some(self.commit(kind, before, after, false, sound).await)
        } else if self.inserts() && (before.slot.is_some() || single) {
            let Some(other) = before.slot.clone() else {
                return Some(self.unchanged(kind, None));
            };
            if !accepts(kind, &other).await {
                return None;
            }
            let failed = (!single).then_some(ClickSound::InsertFail);
            if !self.can_take {
                return Some(self.unchanged(kind, failed));
            }
            if let Some(index) = shared {
                after.contents[index] = None;
            }
            let prioritized = after.selected_item;
            let moved = try_insert(&mut after, kind, &other, prioritized, single).await;
            // A result slot gives its whole stack or nothing
            if moved == 0 || (moved < other.count && !self.allow_modification) {
                return Some(ClickResult {
                    selected_item: after.selected_item,
                    ..self.unchanged(kind, failed)
                });
            }
            let rest = other.with_count(other.count - moved);
            if let Some(index) = shared {
                after.contents[index] = match (after.contents[index].take(), rest) {
                    (Some(stored), Some(rest)) => {
                        if !stored.is_same_item(&rest).await {
                            return Some(self.unchanged(kind, failed));
                        }
                        stored.with_count(stored.count.saturating_add(rest.count))
                    }
                    (stored, rest) => stored.or(rest),
                };
            } else {
                after.slot = rest;
            }
            let sound = (!single).then_some(ClickSound::Insert);
            Some(self.commit(kind, before, after, false, sound).await)
        } else {
            None
        }
    }

    /// The storage is in the clicked slot.
    async fn other_stacked_on_me(&self, kind: StorageKind, before: State) -> Option<ClickResult> {
        let single = self.is_single_mode();
        if !self.pickup.secondary && before.cursor.is_none() {
            return single.then(|| self.unchanged(kind, None));
        }
        let mut after = before.clone();
        let sound = if self.removes() && (before.cursor.is_none() || single) {
            if !self.allow_modification {
                return Some(self.unchanged(kind, None));
            }
            let removed = remove_one(&mut after, before.cursor.as_ref(), single).await;
            let Some((removed, _)) = removed else {
                return Some(self.unchanged(kind, None));
            };
            let held = count(before.cursor.as_ref()) as u8;
            after.cursor = removed.with_count(removed.count.saturating_add(held));
            ClickSound::Remove
        } else if self.inserts()
            && let Some(cursor) = &before.cursor
        {
            if !self.allow_modification {
                return Some(self.unchanged(kind, None));
            }
            let moved = if accepts(kind, cursor).await {
                let prioritized = after.selected_item;
                try_insert(&mut after, kind, cursor, prioritized, single).await
            } else {
                0
            };
            if moved == 0 {
                let sound = (!single).then_some(ClickSound::InsertFail);
                return Some(ClickResult {
                    selected_item: after.selected_item,
                    ..self.unchanged(kind, sound)
                });
            }
            after.cursor = cursor.with_count(cursor.count - moved);
            ClickSound::Insert
        } else {
            return None;
        };
        let sound = (!single).then_some(sound);
        Some(self.commit(kind, before, after, true, sound).await)
    }

    /// The mod lets the normal click run but skips what bundles do with it, so a bundle and a
    /// storage only trade places.
    async fn swap_with_bundle(&self) -> Option<ClickResult> {
        let (Some(slot), Some(cursor)) = (&self.slot, &self.cursor) else {
            return None;
        };
        if !slot.has_tag(BUNDLES).await && !cursor.has_tag(BUNDLES).await {
            return None;
        }
        self.inventory
            .change_screen_slot(
                self.pickup.sync_id,
                self.pickup.slot,
                change(Some(slot), Some(cursor)).await,
                change(Some(cursor), Some(slot)).await,
                None,
            )
            .await;
        Some(ClickResult {
            sound: None,
            selected_item: self.selected_item,
            used_ender_chest: self.touches_ender_chest(),
        })
    }

    fn unchanged(&self, kind: StorageKind, sound: Option<ClickSound>) -> ClickResult {
        ClickResult {
            sound,
            selected_item: self.selected_item,
            used_ender_chest: kind == StorageKind::EnderChest,
        }
    }

    /// Writes the click back in one step, or not at all.
    async fn commit(
        &self,
        kind: StorageKind,
        before: State,
        mut after: State,
        storage_in_slot: bool,
        sound: Option<ClickSound>,
    ) -> ClickResult {
        let shared = self.shared_slot(kind);
        if let Some(index) = shared {
            after.slot.clone_from(&after.contents[index]);
        }
        let shared = shared.is_some();
        // Leftovers without a place, such as a shulker box that cannot go back into a shulker box
        if total(&before, shared) != total(&after, shared) {
            return self.unchanged(kind, None);
        }

        let ender_chest = match kind {
            StorageKind::ShulkerBox => {
                let storage = if storage_in_slot {
                    &mut after.slot
                } else {
                    &mut after.cursor
                };
                let Some(storage) = storage else {
                    return self.unchanged(kind, None);
                };
                let filled = storage.build().await;
                let mut contents = Vec::with_capacity(after.contents.len());
                for stack in &after.contents {
                    contents.push(build(stack.as_ref()).await);
                }
                if !filled.set_container_contents(contents).await {
                    return self.unchanged(kind, None);
                }
                storage.item = Rc::new(filled);
                None
            }
            StorageKind::EnderChest => {
                let mut changes = Vec::with_capacity(STORAGE_SIZE);
                for (expected, item) in before.contents.iter().zip(&after.contents) {
                    changes.push(change(expected.as_ref(), item.as_ref()).await);
                }
                Some(changes)
            }
        };
        let changed = self
            .inventory
            .change_screen_slot(
                self.pickup.sync_id,
                self.pickup.slot,
                change(before.slot.as_ref(), after.slot.as_ref()).await,
                change(before.cursor.as_ref(), after.cursor.as_ref()).await,
                ender_chest,
            )
            .await;
        if !changed {
            return self.unchanged(kind, None);
        }
        ClickResult {
            sound,
            selected_item: after.selected_item,
            used_ender_chest: kind == StorageKind::EnderChest,
        }
    }
}

async fn build_stack(item: Option<ItemStack>) -> Option<Stack> {
    match item {
        Some(item) => Some(Stack::load(item).await),
        None => None,
    }
}

async fn kind_of(stack: Option<&Stack>) -> Option<StorageKind> {
    match stack {
        Some(stack) => stack.storage_kind().await,
        None => None,
    }
}

fn total(state: &State, slot_is_in_contents: bool) -> u32 {
    let slot = if slot_is_in_contents {
        0
    } else {
        count(state.slot.as_ref())
    };
    let contents: u32 = state
        .contents
        .iter()
        .map(|stack| count(stack.as_ref()))
        .sum();
    slot + count(state.cursor.as_ref()) + contents
}

async fn accepts(kind: StorageKind, item: &Stack) -> bool {
    kind == StorageKind::EnderChest || !item.has_tag(SHULKER_BOXES).await
}

/// Moves as much of `item` into the storage as fits and returns how much that was.
async fn try_insert(
    state: &mut State,
    kind: StorageKind,
    item: &Stack,
    prioritized: i32,
    single: bool,
) -> u8 {
    if !accepts(kind, item).await {
        return 0;
    }
    let limit = if single {
        item.count.min(1)
    } else {
        item.count
    };
    let mut rest = limit;
    let mut last_slot = NO_SELECTED_ITEM;

    let prioritized = usize::try_from(prioritized)
        .ok()
        .filter(|slot| *slot < STORAGE_SIZE);
    for slot in prioritized.into_iter().chain(0..STORAGE_SIZE) {
        let Some(target) = &mut state.contents[slot] else {
            continue;
        };
        let space = target.max_count.saturating_sub(target.count);
        if space == 0 || !target.is_same_item(item).await {
            continue;
        }
        let moved = rest.min(space);
        target.count += moved;
        rest -= moved;
        if rest == 0 {
            last_slot = slot as i32;
            break;
        }
    }
    if rest > 0 && item.max_count > 0 {
        for (slot, target) in state.contents.iter_mut().take(STORAGE_SIZE).enumerate() {
            if target.is_some() {
                continue;
            }
            let moved = rest.min(item.max_count);
            *target = item.with_count(moved);
            rest -= moved;
            last_slot = slot as i32;
            if rest == 0 {
                break;
            }
        }
    }
    state.selected_item = last_slot;
    limit - rest
}

/// Takes the selected stack out of the storage, or else the last one that goes with `held`, and
/// returns it with the slot it came from.
async fn remove_one(state: &mut State, held: Option<&Stack>, single: bool) -> Option<(Stack, i32)> {
    let limit = |stack: &Stack| if single { 1 } else { stack.count };
    let selected = usize::try_from(state.selected_item)
        .ok()
        .filter(|slot| *slot < STORAGE_SIZE);
    if let Some(slot) = selected
        && let Some(stack) = &state.contents[slot]
        && combines(held, stack).await
    {
        let removed = limit(stack);
        if stack.count <= removed {
            // The previous filled slot, which can be this one again if it is the only one
            state.selected_item = (1..=STORAGE_SIZE)
                .map(|step| (slot + STORAGE_SIZE - step) % STORAGE_SIZE)
                .find(|slot| state.contents[*slot].is_some())
                .map_or(NO_SELECTED_ITEM, |slot| slot as i32);
        }
        return take(state, slot, removed);
    }
    for slot in (0..STORAGE_SIZE).rev() {
        let Some(stack) = &state.contents[slot] else {
            continue;
        };
        if !combines(held, stack).await {
            continue;
        }
        let removed = limit(stack);
        state.selected_item = if stack.count <= removed {
            NO_SELECTED_ITEM
        } else {
            slot as i32
        };
        return take(state, slot, removed);
    }
    None
}

fn take(state: &mut State, slot: usize, amount: u8) -> Option<(Stack, i32)> {
    let stack = state.contents[slot].take()?;
    state.contents[slot] = stack.with_count(stack.count.saturating_sub(amount));
    Some((stack.with_count(amount.min(stack.count))?, slot as i32))
}

async fn combines(held: Option<&Stack>, stack: &Stack) -> bool {
    match held {
        Some(held) => held.count < stack.max_count && held.is_same_item(stack).await,
        None => true,
    }
}
