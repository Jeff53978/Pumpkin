//! The old proxy's TAB 6.0.1 `layout` feature: every Java player sees 80 fake tab entries in
//! columns, filled with all online players in sorting order. Empty slots show the default skin.
//! Ported from TAB's `FakeEntryLayout`, `PlayerSlot` and `LayoutLatencyRefresher`.

use std::collections::HashMap;

use crate::legacy;
use pumpkin_plugin_api::{
    JavaPlayer, Server,
    common::GameMode,
    wit::pumpkin::plugin::{
        player::{PlayerSkin, TabEntryProfile, TabEntryUpdate},
        uuid::Uuid,
    },
};

/// Most slots the layout grows to: four columns of `COLUMN_HEIGHT`.
pub const SLOT_COUNT: u64 = 80;
/// Entries the client stacks in one tab list column.
const COLUMN_HEIGHT: u64 = 20;

/// One column per `COLUMN_HEIGHT` players, so a quiet server gets a narrow tab list.
fn slots_for(players: usize) -> u64 {
    (players as u64).div_ceil(COLUMN_HEIGHT).clamp(1, SLOT_COUNT / COLUMN_HEIGHT) * COLUMN_HEIGHT
}

/// One online player as the layout shows them.
pub struct SlotPlayer {
    pub id: String,
    /// TAB's tab format: prefix, custom tab name and suffix, as legacy text.
    pub display: String,
    pub skin: Option<PlayerSkin>,
    pub ping: i32,
}

#[derive(Clone, PartialEq, Eq)]
struct SlotState {
    occupant: Option<String>,
    display: String,
    latency: i32,
}

#[derive(Default)]
pub struct Layouts {
    /// What each viewer's client currently shows, by viewer UUID.
    sent: HashMap<String, Vec<SlotState>>,
}

/// `new UUID(0, translateSlot(slot))` with `direction: COLUMNS`.
const fn slot_uuid(slot: u64) -> Uuid {
    Uuid { high: 0, low: slot }
}

/// `Integer.MAX_VALUE - translateSlot(slot)`: 1.21.2+ clients sort by list order.
fn list_order(slot: u64) -> i32 {
    i32::MAX - i32::try_from(slot).unwrap_or(i32::MAX)
}

fn full_entry(slot: u64, state: &SlotState, skin: Option<PlayerSkin>) -> TabEntryUpdate {
    TabEntryUpdate {
        id: slot_uuid(slot),
        add: Some(TabEntryProfile {
            name: String::new(),
            skin,
        }),
        game_mode: Some(GameMode::Survival),
        listed: Some(true),
        latency: Some(state.latency),
        display_name: Some(Some(legacy(&state.display))),
        list_order: Some(list_order(slot)),
        show_hat: Some(true),
    }
}

const fn empty_update(slot: u64) -> TabEntryUpdate {
    TabEntryUpdate {
        id: slot_uuid(slot),
        add: None,
        game_mode: None,
        listed: None,
        latency: None,
        display_name: None,
        list_order: None,
        show_hat: None,
    }
}

impl Layouts {
    /// Sends new viewers the whole layout and existing viewers what changed since last time.
    /// `players` must already be in TAB's sorting order.
    pub fn refresh(
        &mut self,
        server: &Server,
        players: &[SlotPlayer],
        default_skin: &PlayerSkin,
        empty_slot_ping: i32,
    ) {
        let wanted: Vec<SlotState> = (0..slots_for(players.len()))
            .map(|index| {
                players.get(index as usize).map_or(
                    SlotState {
                        occupant: None,
                        display: String::new(),
                        latency: empty_slot_ping,
                    },
                    |player| SlotState {
                        occupant: Some(player.id.clone()),
                        display: player.display.clone(),
                        latency: player.ping,
                    },
                )
            })
            .collect();
        let skin_of = |state: &SlotState| {
            state
                .occupant
                .as_ref()
                .and_then(|id| players.iter().find(|player| &player.id == id))
                .and_then(|player| player.skin.clone())
                .or_else(|| Some(default_skin.clone()))
        };

        let mut online = Vec::new();
        for viewer in server.get_all_players() {
            let Some(java) = viewer.as_java() else {
                continue;
            };
            let id = viewer.get_id().to_string();
            match self.sent.get(&id) {
                None => send_all(&java, &wanted, &skin_of),
                Some(sent) if sent.len() == wanted.len() => {
                    send_changes(&java, sent, &wanted, &skin_of);
                }
                Some(sent) => {
                    // The column count changed: start the grid over.
                    let stale: Vec<Uuid> = (1..=sent.len() as u64).map(slot_uuid).collect();
                    java.remove_tab_entries(&stale);
                    send_all(&java, &wanted, &skin_of);
                }
            }
            self.sent.insert(id.clone(), wanted.clone());
            online.push(id);
        }
        self.sent.retain(|id, _| online.contains(id));
    }

    /// Removes the fake entries from every viewer that still has them.
    pub fn clear(&mut self, server: &Server) {
        if self.sent.is_empty() {
            return;
        }
        for viewer in server.get_all_players() {
            let Some(sent) = self.sent.get(&viewer.get_id().to_string()) else {
                continue;
            };
            let Some(java) = viewer.as_java() else {
                continue;
            };
            let stale: Vec<Uuid> = (1..=sent.len() as u64).map(slot_uuid).collect();
            java.remove_tab_entries(&stale);
            viewer.set_tab_list_listed(true);
        }
        self.sent.clear();
    }

    /// Forgets a viewer, so they get the whole layout again on their next join.
    pub fn forget(&mut self, viewer: &str) {
        self.sent.remove(viewer);
    }
}

fn send_all(
    java: &JavaPlayer,
    wanted: &[SlotState],
    skin_of: &impl Fn(&SlotState) -> Option<PlayerSkin>,
) {
    let entries = (1..=wanted.len() as u64)
        .zip(wanted)
        .map(|(slot, state)| full_entry(slot, state, skin_of(state)))
        .collect();
    java.update_tab_entries(entries);
}

fn send_changes(
    java: &JavaPlayer,
    sent: &[SlotState],
    wanted: &[SlotState],
    skin_of: &impl Fn(&SlotState) -> Option<PlayerSkin>,
) {
    let mut removed = Vec::new();
    let mut updates = Vec::new();
    for ((slot, old), new) in (1..=wanted.len() as u64).zip(sent).zip(wanted) {
        if old.occupant != new.occupant {
            // PlayerSlot.setPlayer: the entry is removed and added again with the new skin.
            removed.push(slot_uuid(slot));
            updates.push(full_entry(slot, new, skin_of(new)));
            continue;
        }
        let mut update = empty_update(slot);
        if old.display != new.display {
            update.display_name = Some(Some(legacy(&new.display)));
        }
        if old.latency != new.latency {
            update.latency = Some(new.latency);
        }
        if update.display_name.is_some() || update.latency.is_some() {
            updates.push(update);
        }
    }
    if !removed.is_empty() {
        java.remove_tab_entries(&removed);
    }
    if !updates.is_empty() {
        java.update_tab_entries(updates);
    }
}
