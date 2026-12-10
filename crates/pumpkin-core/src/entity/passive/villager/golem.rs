use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use pumpkin_data::entity::EntityType;

use crate::entity::EntityBase;
use crate::entity::ai::brain::BrainState;
use crate::entity::ai::brain::memory::types;
use crate::entity::ai::brain::sensing::golem::golem_detected;
use crate::entity::passive::iron_golem::IronGolemEntity;
use crate::entity::spawn_util::{SpawnStrategy, try_spawn_mob};
use crate::world::World;

use super::VillagerEntity;

const GOLEM_SPAWN_ATTEMPTS: i32 = 10;
const GOLEM_SPAWN_RANGE_XZ: i32 = 8;
const GOLEM_SPAWN_RANGE_Y: i32 = 6;
const VILLAGER_SEARCH_INFLATE: f64 = 10.0;
const VILLAGER_AGREEMENT_LIMIT: usize = 5;
const LAST_SLEPT_SPAWN_WINDOW: i64 = 24_000;
/// Seconds between two golem spawn diagnostics, so a big farm does not flood the log.
const GOLEM_LOG_INTERVAL_SECONDS: i64 = 30;

static LAST_GOLEM_LOG: AtomicI64 = AtomicI64::new(0);

fn golem_log_due() -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(0));
    let last = LAST_GOLEM_LOG.load(Ordering::Relaxed);
    now - last >= GOLEM_LOG_INTERVAL_SECONDS
        && LAST_GOLEM_LOG
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

impl VillagerEntity {
    #[must_use]
    pub fn wants_to_spawn_golem(&self, state: &BrainState, game_time: i64) -> bool {
        let slept_recently = state
            .get(types::LAST_SLEPT)
            .is_some_and(|last_slept| game_time - *last_slept < LAST_SLEPT_SPAWN_WINDOW);
        slept_recently && !state.has_memory_value(types::GOLEM_DETECTED_RECENTLY.id())
    }

    pub fn spawn_golem_if_needed(
        &self,
        state: &mut BrainState,
        world: &Arc<World>,
        timestamp: i64,
        villagers_needed_to_agree: i32,
    ) {
        if !self.wants_to_spawn_golem(state, timestamp) {
            return;
        }
        let search_box = self.get_entity().bounding_box.load().expand(
            VILLAGER_SEARCH_INFLATE,
            VILLAGER_SEARCH_INFLATE,
            VILLAGER_SEARCH_INFLATE,
        );
        let nearby_villagers: Vec<_> = world
            .get_entities_at_box(&search_box)
            .into_iter()
            .filter(|entity| entity.get_entity().entity_type == &EntityType::VILLAGER)
            .collect();
        let self_id = self.get_entity().entity_id;
        let mut agreeing = 0;
        for entity in &nearby_villagers {
            if agreeing >= VILLAGER_AGREEMENT_LIMIT {
                break;
            }
            let wants_golem = if entity.get_entity().entity_id == self_id {
                self.wants_to_spawn_golem(state, timestamp)
            } else if let Some(villager) = entity.cast_any().downcast_ref::<Self>() {
                villager.mob_entity.with_brain(villager, |brain| {
                    villager.wants_to_spawn_golem(brain, timestamp)
                })
            } else {
                false
            };
            if wants_golem {
                agreeing += 1;
            }
        }
        if agreeing < villagers_needed_to_agree as usize {
            if golem_log_due() {
                tracing::info!(
                    "Golem spawn at {:?}: only {agreeing} of {villagers_needed_to_agree} nearby villagers want one ({} villagers in range)",
                    self.get_entity().block_pos.load(),
                    nearby_villagers.len()
                );
            }
            return;
        }
        let block_position = self.get_entity().block_pos.load();
        if try_spawn_mob(
            &EntityType::IRON_GOLEM,
            IronGolemEntity::new,
            world,
            &block_position,
            GOLEM_SPAWN_ATTEMPTS,
            GOLEM_SPAWN_RANGE_XZ,
            GOLEM_SPAWN_RANGE_Y,
            SpawnStrategy::LegacyIronGolem,
            false,
        )
        .is_none()
        {
            if golem_log_due() {
                tracing::info!(
                    "Golem spawn at {:?}: {agreeing} villagers agree but there is no valid spot for a golem",
                    self.get_entity().block_pos.load()
                );
            }
            return;
        }
        tracing::info!("Iron golem summoned by villagers at {:?}", block_position);
        for entity in &nearby_villagers {
            if entity.get_entity().entity_id == self_id {
                golem_detected(state);
            } else if let Some(villager) = entity.cast_any().downcast_ref::<Self>() {
                villager
                    .mob_entity
                    .with_brain(villager, |brain| golem_detected(brain));
            }
        }
    }
}
