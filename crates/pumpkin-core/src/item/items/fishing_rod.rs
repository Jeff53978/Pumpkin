use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::entity::player::Player;
use crate::entity::projectile::apply_on_projectile_spawned;
use crate::entity::projectile::fishing_bobber::FishingBobberEntity;
use crate::item::{ItemBehaviour, ItemMetadata};
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::statistic::StatisticCategory;
use pumpkin_util::Hand;

pub struct FishingRodItem;

impl ItemMetadata for FishingRodItem {
    fn ids() -> Box<[u16]> {
        Box::new([Item::FISHING_ROD.id])
    }
}

impl ItemBehaviour for FishingRodItem {
    fn normal_use(&self, item: &Item, player: &Player) {
        let (yaw, pitch) = player.rotation();
        self.normal_use_with_hand(item, player, yaw, pitch, Hand::Right);
    }

    fn normal_use_with_hand(&self, item: &Item, player: &Player, yaw: f32, pitch: f32, hand: Hand) {
        let world = player.world();
        let bobber_id = player.fishing_bobber.load(Ordering::Relaxed);
        let rod = player.inventory().get_stack_in_hand(hand);

        if bobber_id == -1 {
            // Cast
            world.play_sound_fine(
                Sound::EntityFishingBobberThrow,
                SoundCategory::Neutral,
                &player.position(),
                0.5,
                0.4 / (rand::random::<f32>() * 0.4 + 0.8),
            );

            let time_reduction =
                (crate::enchantment::helper::EnchantmentHelper::modify_fishing_time_reduction(
                    &rod, 0.0,
                ) * 20.0) as i32;
            let luck_bonus =
                crate::enchantment::helper::EnchantmentHelper::modify_fishing_luck_bonus(&rod, 0.0)
                    as i32;
            let bobber = FishingBobberEntity::new(player, yaw, pitch, luck_bonus, time_reduction);
            player
                .fishing_bobber
                .store(bobber.entity.entity_id, Ordering::Relaxed);
            let bobber = Arc::new(bobber);
            world.spawn_entity(bobber.clone());
            apply_on_projectile_spawned(&bobber.entity, &rod, None, None);

            player.increment_stat(StatisticCategory::Used, i32::from(item.id), 1);
            player
                .living_entity
                .cause_use_vibration(&rod, GameEvent::ItemInteractStart);
        } else {
            // Reel in
            let dmg = world
                .get_entity_by_id(bobber_id)
                .and_then(|bobber| {
                    bobber
                        .cast_any()
                        .downcast_ref::<FishingBobberEntity>()
                        .map(|bobber| bobber.retrieve(&rod))
                })
                .unwrap_or(0);
            player.fishing_bobber.store(-1, Ordering::Relaxed);

            if dmg > 0 {
                let slot = if hand == Hand::Left {
                    EquipmentSlot::OFF_HAND
                } else {
                    EquipmentSlot::MAIN_HAND
                };
                player.damage_item_in_slot(&slot, dmg);
            }

            world.play_sound_fine(
                Sound::EntityFishingBobberRetrieve,
                SoundCategory::Neutral,
                &player.position(),
                1.0,
                0.4 / (rand::random::<f32>() * 0.4 + 0.8),
            );
            player
                .living_entity
                .cause_use_vibration(&rod, GameEvent::ItemInteractFinish);
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
