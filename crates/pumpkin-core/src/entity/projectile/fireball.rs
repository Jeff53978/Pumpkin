use crate::entity::projectile::owner::ProjectileOwner;
use std::sync::atomic::Ordering;
use std::sync::{PoisonError, RwLock};

use pumpkin_data::damage::DamageType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::VarInt;
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_util::math::atomic_f32::AtomicF32;
use pumpkin_util::math::vector3::Vector3;

use crate::{
    entity::{
        Entity, EntityBase,
        projectile::{HurtingProjectile, ProjectileHit, ThrownItemEntity},
    },
    server::Server,
    world::{Explosion, ExplosionInteraction},
};

pub const DEFAULT_EXPLOSION_POWER: f32 = 1.0;

/// Vanilla `Fireball`: the item a large or small fireball carries and renders as.
pub struct FireballItem(RwLock<ItemStack>);

impl Default for FireballItem {
    fn default() -> Self {
        Self(RwLock::new(Self::get_default_item()))
    }
}

impl FireballItem {
    fn get_default_item() -> ItemStack {
        ItemStack::new(1, &Item::FIRE_CHARGE)
    }

    pub fn get_item(&self) -> ItemStack {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Carries one of `source`, or the default item when it is empty.
    pub fn set_item(&self, entity: &Entity, source: &ItemStack) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = if source.is_empty() {
            Self::get_default_item()
        } else {
            source.copy_with_count(1)
        };
        self.sync(entity);
    }

    pub fn sync(&self, entity: &Entity) {
        entity.set_synced_data(
            pumpkin_data::tracked_data::fireball::ITEM_STACK,
            ItemStackSerializer::from(self.get_item()),
        );
    }

    pub fn write_nbt(&self, nbt: &mut NbtCompound) {
        if let Some(item) = self.get_item().to_nbt() {
            nbt.put_compound("Item", item);
        }
    }

    pub fn read_nbt(&self, entity: &Entity, nbt: &NbtCompound) {
        let item = nbt
            .get_compound("Item")
            .and_then(ItemStack::read_item_stack)
            .unwrap_or_else(Self::get_default_item);
        self.set_item(entity, &item);
    }
}

pub struct FireballEntity {
    pub thrown: HurtingProjectile,
    pub item: FireballItem,
    pub explosion_power: AtomicF32,
}

impl FireballEntity {
    fn explode(&self) {
        let world = self.get_entity().world.load();
        let mut explosion = Explosion::new(
            self.get_explosion_power(),
            self.get_entity().pos.load(),
            world.get_block_interaction(ExplosionInteraction::Mob),
        )
        .with_source(self);
        if world.level_info.load().game_rules.mob_griefing {
            explosion = explosion.with_fire();
        }
        world.run_explosion(&explosion);
    }

    #[must_use]
    pub fn new(entity: Entity) -> Self {
        let thrown = ThrownItemEntity {
            entity,
            owner: ProjectileOwner::none(),
            gravity: 0.0,
        };
        Self::from_projectile(HurtingProjectile::new(
            thrown,
            HurtingProjectile::DEFAULT_ACCELERATION_POWER,
        ))
    }

    /// Keeps the position of `entity`, the shooter places its fireballs itself.
    #[must_use]
    pub fn new_shot(entity: Entity, shooter: &Entity, direction: Vector3<f64>) -> Self {
        Self::from_projectile(HurtingProjectile::new_shot(entity, shooter, direction))
    }

    fn from_projectile(thrown: HurtingProjectile) -> Self {
        Self {
            thrown,
            item: FireballItem::default(),
            explosion_power: AtomicF32::new(DEFAULT_EXPLOSION_POWER),
        }
    }

    pub fn get_explosion_power(&self) -> f32 {
        self.explosion_power.load(Ordering::Relaxed)
    }

    pub fn set_explosion_power(&self, power: f32) {
        self.explosion_power.store(power, Ordering::Relaxed);
    }
}

impl EntityBase for FireballEntity {
    fn can_hit(&self) -> bool {
        super::is_redirectable(self.get_entity())
    }

    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.thrown.owner)
    }

    fn java_spawn_data(&self) -> VarInt {
        self.thrown.java_spawn_data()
    }

    fn on_deflection(&self, by_attack: bool) {
        self.thrown.on_deflection(by_attack);
    }

    fn projectile_acceleration_power(&self) -> Option<f64> {
        Some(self.thrown.acceleration_power())
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        self.thrown.write_nbt(nbt);
        self.item.write_nbt(nbt);
        nbt.put_byte("ExplosionPower", self.get_explosion_power() as i8);
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        self.thrown.read_nbt(nbt);
        self.item.read_nbt(self.get_entity(), nbt);
        self.set_explosion_power(f32::from(nbt.get_byte("ExplosionPower").unwrap_or(1)));
    }

    fn init_data_tracker(&self) {
        self.item.sync(self.get_entity());
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        self.thrown.process_tick(
            caller,
            server,
            HurtingProjectile::INERTIA,
            HurtingProjectile::LIQUID_INERTIA,
            true,
            |_| true,
            || self.explode(),
        );
    }

    fn get_entity(&self) -> &Entity {
        self.thrown.get_entity()
    }

    fn get_living_entity(&self) -> Option<&crate::entity::living::LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    fn on_hit(&self, hit: ProjectileHit) {
        let world = self.get_entity().world.load();
        if let ProjectileHit::Entity {
            ref entity,
            hit_pos,
            ..
        } = hit
        {
            let owner = self.thrown.owner.get(&world);
            let damage_type = if owner.is_some() {
                DamageType::FIREBALL
            } else {
                DamageType::UNATTRIBUTED_FIREBALL
            };
            entity.damage_with_context(
                entity.as_ref(),
                6.0,
                damage_type,
                Some(hit_pos),
                Some(self),
                owner.as_deref(),
            );
            crate::enchantment::EnchantmentHelper::do_post_attack_effects(
                entity.as_ref(),
                owner.as_deref(),
                Some(self),
                damage_type,
            );
        }

        self.explode();
    }
}
