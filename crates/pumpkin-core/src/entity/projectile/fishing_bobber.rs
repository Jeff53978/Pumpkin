use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};

use crossbeam::atomic::AtomicCell;
use pumpkin_data::Block;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::entity::{EntityStatus, EntityType};
use pumpkin_data::fluid::Fluid;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data;
use pumpkin_protocol::bedrock::server::ActorEventID;
use pumpkin_util::Hand;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::random::{RandomImpl, legacy_rand::LegacyRand};
use pumpkin_world::clip::ClipBlock;
use rand::RngExt;

use crate::entity::experience_orb::ExperienceOrbEntity;
use crate::entity::item::ItemEntity;
use crate::entity::projectile::owner::ProjectileOwner;
use crate::entity::projectile::{
    ProjectileHit, get_hit_result_on_move_vector, hit_target_or_deflect_self, update_rotation,
};
use crate::entity::{Entity, EntityBase, RemovalReason, living::LivingEntity, player::Player};
use crate::server::Server;
use crate::world::World;
use crate::world::loot::{LootContextParameters, LootTableHandle, generate_loot_from_handle};

const MAX_OUT_OF_WATER_TIME: i32 = 10;
const MAX_LIFE: i32 = 1200;
const MAX_OWNER_DISTANCE_SQUARED: f64 = 1024.0;
const GRAVITY: f64 = 0.03f32 as f64;
const INERTIA: f64 = 0.92;

/// Vanilla `FishingHook.FishHookState`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FishHookState {
    Flying,
    HookedInEntity,
    Bobbing,
}

/// Vanilla `FishingHook.OpenWaterType`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenWaterType {
    AboveWater,
    InsideWater,
    Invalid,
}

pub struct FishingBobberEntity {
    pub entity: Entity,
    pub owner: ProjectileOwner,
    synchronized_random: Mutex<LegacyRand>,
    biting: AtomicBool,
    out_of_water_time: AtomicI32,
    life: AtomicI32,
    nibble: AtomicI32,
    time_until_lured: AtomicI32,
    time_until_hooked: AtomicI32,
    fish_angle: AtomicCell<f32>,
    open_water: AtomicBool,
    hooked_entity_id: AtomicCell<Option<i32>>,
    current_state: AtomicCell<FishHookState>,
    luck: i32,
    lure_speed: i32,
}

impl FishingBobberEntity {
    /// A hook cast by `owner`, in front of their eyes and moving where they look.
    pub fn new(owner: &Player, yaw: f32, pitch: f32, luck: i32, lure_speed: i32) -> Self {
        let y_angle = -yaw.to_radians() - std::f32::consts::PI;
        let x_angle = -pitch.to_radians();
        let (y_sin, y_cos) = y_angle.sin_cos();
        let x_cos = -x_angle.cos();
        let x_sin = x_angle.sin();
        let owner_pos = owner.position();
        let pos = Vector3::new(
            f64::from(y_sin).mul_add(-0.3, owner_pos.x),
            owner.eye_position().y,
            f64::from(y_cos).mul_add(-0.3, owner_pos.z),
        );
        let direction = Vector3::new(
            f64::from(-y_sin),
            f64::from((-(x_sin / x_cos)).clamp(-5.0, 5.0)),
            f64::from(-y_cos),
        );
        let distance = direction.length();
        let speed =
            || 0.6 / distance + 0.5 + 0.010_336_5 * (rand::random::<f64>() - rand::random::<f64>());
        let velocity = direction.multiply(speed(), speed(), speed());

        let entity = Entity::new(owner.world(), pos, &EntityType::FISHING_BOBBER);
        entity.velocity.store(velocity);
        entity.set_rotation(
            velocity.x.atan2(velocity.z).to_degrees() as f32,
            velocity.y.atan2(velocity.horizontal_length()).to_degrees() as f32,
        );
        // The client drops a bobber whose spawn packet doesn't name its owner.
        entity.data.store(owner.entity_id(), Relaxed);

        Self {
            entity,
            owner: ProjectileOwner::new(Some(owner.get_entity())),
            synchronized_random: Mutex::new(LegacyRand::from_seed(0)),
            biting: AtomicBool::new(false),
            out_of_water_time: AtomicI32::new(0),
            life: AtomicI32::new(0),
            nibble: AtomicI32::new(0),
            time_until_lured: AtomicI32::new(0),
            time_until_hooked: AtomicI32::new(0),
            fish_angle: AtomicCell::new(0.0),
            open_water: AtomicBool::new(true),
            hooked_entity_id: AtomicCell::new(None),
            current_state: AtomicCell::new(FishHookState::Flying),
            luck: luck.max(0),
            lure_speed: lure_speed.max(0),
        }
    }

    #[must_use]
    pub fn is_open_water_fishing(&self) -> bool {
        self.open_water.load(Relaxed)
    }

    fn player_owner(&self, world: &World) -> Option<Arc<Player>> {
        self.owner.get(world)?;
        world
            .server
            .upgrade()?
            .get_player_by_uuid(self.owner.uuid()?)
    }

    fn should_stop_fishing(&self, owner: &Player) -> bool {
        if owner.can_interact_with_level() {
            let holds_rod = [Hand::Right, Hand::Left].into_iter().any(|hand| {
                owner.inventory().get_stack_in_hand(hand).item.id == Item::FISHING_ROD.id
            });
            if holds_rod
                && self
                    .entity
                    .pos
                    .load()
                    .squared_distance_to_vec(&owner.position())
                    <= MAX_OWNER_DISTANCE_SQUARED
            {
                return false;
            }
        }
        self.entity.remove();
        true
    }

    /// Reels the line in and returns the damage for the rod.
    pub fn retrieve(&self, rod: &ItemStack) -> i32 {
        let world = self.entity.world.load_full();
        let Some(owner) = self.player_owner(&world) else {
            return 0;
        };
        if self.should_stop_fishing(&owner) {
            return 0;
        }

        let mut damage = 0;
        if let Some(hooked) = self.hooked_entity(&world) {
            self.pull_entity(&owner, hooked.as_ref());
            world.send_entity_status(
                &self.entity,
                EntityStatus::FishingRodReelIn,
                ActorEventID::FishhookHookTime,
            );
            damage = if hooked.get_entity().entity_type == &EntityType::ITEM {
                3
            } else {
                5
            };
        } else if self.nibble.load(Relaxed) > 0 {
            self.catch_loot(&world, &owner, rod);
            damage = 1;
        }

        if self.entity.on_ground.load(Relaxed) {
            damage = 2;
        }
        self.entity.remove();
        damage
    }

    fn catch_loot(&self, world: &Arc<World>, owner: &Player, rod: &ItemStack) {
        let pos = self.entity.pos.load();
        let owner_pos = owner.position();
        let params = LootContextParameters {
            position: Some(pos),
            tool: Some(rod.clone()),
            this_entity: Some(self),
            world: Some(world),
            luck: self.luck as f32
                + owner.living_entity.get_attribute_value(&Attributes::LUCK) as f32,
            ..Default::default()
        };
        let handle = world
            .server
            .upgrade()
            .and_then(|server| {
                server
                    .datapack_manager
                    .get_loot_table("minecraft:gameplay/fishing")
            })
            .unwrap_or(LootTableHandle::Static(
                &pumpkin_data::loot_table::GAMEPLAY_FISHING,
            ));
        let delta = owner_pos - pos;
        let velocity = Vector3::new(
            delta.x * 0.1,
            delta.y.mul_add(0.1, delta.length().sqrt() * 0.08),
            delta.z * 0.1,
        );

        for stack in generate_loot_from_handle(&handle, 0, &params) {
            if stack.is_empty() {
                continue;
            }
            let item = stack.item;
            owner.trigger_advancement(
                crate::entity::player::advancement::trigger::AdvancementTrigger::FishedItem {
                    item_id: format!("minecraft:{}", item.registry_key),
                },
            );
            world.spawn_entity(Arc::new(ItemEntity::new_with_velocity(
                Entity::new(world.clone(), pos, &EntityType::ITEM),
                stack,
                velocity,
                0,
            )));
            ExperienceOrbEntity::spawn_single(
                world,
                owner_pos.add_raw(0.0, 0.5, 0.5),
                rand::rng().random_range(1..=6),
            );
            if item.has_tag(&tag::Item::MINECRAFT_FISHES) {
                owner.increment_stat(
                    pumpkin_data::statistic::StatisticCategory::Custom,
                    pumpkin_data::statistic::CustomStatistic::FishCaught as i32,
                    1,
                );
            }
        }
    }

    /// Players move themselves: their client pulls on the status event.
    fn pull_entity(&self, owner: &Player, hooked: &dyn EntityBase) {
        if hooked.get_player().is_none() {
            let delta = owner.position() - self.entity.pos.load();
            hooked.get_entity().add_velocity(delta * 0.1);
        }
    }

    fn hooked_entity(&self, world: &World) -> Option<Arc<dyn EntityBase>> {
        world.get_entity_by_id(self.hooked_entity_id.load()?)
    }

    fn set_hooked_entity(&self, hooked: Option<&Entity>) {
        let id = hooked.map(|hooked| hooked.entity_id);
        self.hooked_entity_id.store(id);
        self.entity.set_synced_data(
            tracked_data::fishing_bobber::HOOKED_ENTITY,
            id.map_or(0, |id| id + 1),
        );
    }

    fn set_biting(&self, biting: bool) {
        if self.biting.swap(biting, Relaxed) == biting {
            return;
        }
        self.entity
            .set_synced_data(tracked_data::fishing_bobber::BITING, biting);
        if biting {
            let mut velocity = self.entity.velocity.load();
            velocity.y = f64::from(-0.4 * self.synchronized_random().next_inbetween_f32(0.6, 1.0));
            self.entity.velocity.store(velocity);
        }
    }

    fn synchronized_random(&self) -> std::sync::MutexGuard<'_, LegacyRand> {
        self.synchronized_random
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn check_collision(&self, caller: &dyn EntityBase, world: &World, server: &Server) {
        let hit = get_hit_result_on_move_vector(
            caller,
            |other| {
                let entity = other.get_entity();
                (other.can_be_hit_by_projectile() && self.owner.can_hit(world, entity))
                    || (entity.is_alive() && entity.entity_type == &EntityType::ITEM)
            },
            ClipBlock::Collider,
        );
        if let Some(hit) = hit {
            hit_target_or_deflect_self(caller, hit, server);
        }
    }

    fn bob(&self, world: &World, block_pos: BlockPos, liquid_height: f32) {
        let entity = &self.entity;
        let velocity = entity.velocity.load();
        let mut force =
            entity.pos.load().y + velocity.y - f64::from(block_pos.0.y) - f64::from(liquid_height);
        if force.abs() < 0.01 && force != 0.0 {
            force += force.signum() * 0.1;
        }
        let mut velocity = Vector3::new(
            velocity.x * 0.9,
            velocity.y - force * f64::from(rand::random::<f32>()) * 0.2,
            velocity.z * 0.9,
        );

        let open_water =
            if self.nibble.load(Relaxed) <= 0 && self.time_until_hooked.load(Relaxed) <= 0 {
                true
            } else {
                self.open_water.load(Relaxed)
                    && self.out_of_water_time.load(Relaxed) < MAX_OUT_OF_WATER_TIME
                    && Self::calculate_open_water(world, block_pos)
            };
        self.open_water.store(open_water, Relaxed);

        let out_of_water_time = self.out_of_water_time.load(Relaxed);
        if liquid_height > 0.0 {
            self.out_of_water_time
                .store((out_of_water_time - 1).max(0), Relaxed);
            if self.biting.load(Relaxed) {
                let (_, least_significant_bits) = entity.entity_uuid.as_u64_pair();
                let mut random = self.synchronized_random();
                *random =
                    LegacyRand::from_seed(least_significant_bits ^ world.get_world_age() as u64);
                velocity.y -= 0.1 * f64::from(random.next_f32()) * f64::from(random.next_f32());
            }
            entity.velocity.store(velocity);
            self.catching_fish(world, block_pos);
        } else {
            self.out_of_water_time
                .store((out_of_water_time + 1).min(MAX_OUT_OF_WATER_TIME), Relaxed);
            entity.velocity.store(velocity);
        }
    }

    fn catching_fish(&self, world: &World, block_pos: BlockPos) {
        let mut rng = rand::rng();
        let mut fishing_speed = 1;
        let above = block_pos.up();
        if rng.random::<f32>() < 0.25 && world.is_raining_at(&above) {
            fishing_speed += 1;
        }
        if rng.random::<f32>() < 0.5 && !world.can_see_sky(&above) {
            fishing_speed -= 1;
        }

        if self.nibble.load(Relaxed) > 0 {
            if self.nibble.fetch_sub(1, Relaxed) <= 1 {
                self.time_until_lured.store(0, Relaxed);
                self.time_until_hooked.store(0, Relaxed);
                self.set_biting(false);
            }
        } else if self.time_until_hooked.load(Relaxed) > 0 {
            let time_until_hooked =
                self.time_until_hooked.fetch_sub(fishing_speed, Relaxed) - fishing_speed;
            if time_until_hooked > 0 {
                self.spawn_fish_trail(world, time_until_hooked);
            } else {
                self.bite(world);
            }
        } else if self.time_until_lured.load(Relaxed) > 0 {
            let time_until_lured =
                self.time_until_lured.fetch_sub(fishing_speed, Relaxed) - fishing_speed;
            let tease_chance = 0.15
                + match time_until_lured {
                    ..20 => (20 - time_until_lured) as f32 * 0.05,
                    20..40 => (40 - time_until_lured) as f32 * 0.02,
                    40..60 => (60 - time_until_lured) as f32 * 0.01,
                    _ => 0.0,
                };
            if rng.random::<f32>() < tease_chance {
                let angle = rng.random_range(0.0f32..360.0).to_radians();
                let distance = f64::from(rng.random_range(25.0f32..60.0)) * 0.1;
                let fish_pos = self.fish_position(angle, distance);
                if Self::is_water_source(world, fish_pos) {
                    world.spawn_particle(
                        fish_pos,
                        Vector3::new(0.1, 0.0, 0.1),
                        0.0,
                        rng.random_range(2..=3),
                        Particle::Splash,
                    );
                }
            }
            if time_until_lured <= 0 {
                self.fish_angle.store(rng.random_range(0.0f32..360.0));
                self.time_until_hooked
                    .store(rng.random_range(20..=80), Relaxed);
            }
        } else {
            self.time_until_lured
                .store(rng.random_range(100..=600) - self.lure_speed, Relaxed);
        }
    }

    /// The wake of a fish swimming towards the hook.
    fn spawn_fish_trail(&self, world: &World, time_until_hooked: i32) {
        let turn = 9.188 * (rand::random::<f64>() - rand::random::<f64>());
        let fish_angle = self.fish_angle.load() + turn as f32;
        self.fish_angle.store(fish_angle);
        let angle = fish_angle.to_radians();
        let (sin, cos) = angle.sin_cos();
        let fish_pos = self.fish_position(angle, f64::from(time_until_hooked) * 0.1);
        if !Self::is_water_source(world, fish_pos) {
            return;
        }
        if rand::random::<f32>() < 0.15 {
            world.spawn_particle(
                fish_pos.add_raw(0.0, -0.1, 0.0),
                Vector3::new(sin, 0.1, cos),
                0.0,
                1,
                Particle::Bubble,
            );
        }
        let (x, z) = (sin * 0.04, cos * 0.04);
        for offset in [Vector3::new(z, 0.01, -x), Vector3::new(-z, 0.01, x)] {
            world.spawn_particle(fish_pos, offset, 1.0, 0, Particle::Fishing);
        }
    }

    fn bite(&self, world: &World) {
        let pos = self.entity.pos.load();
        world.play_sound_fine(
            Sound::EntityFishingBobberSplash,
            SoundCategory::Neutral,
            &pos,
            0.25,
            (rand::random::<f32>() - rand::random::<f32>()).mul_add(0.4, 1.0),
        );
        let width = self.entity.width();
        for particle in [Particle::Bubble, Particle::Fishing] {
            world.spawn_particle(
                pos.add_raw(0.0, 0.5, 0.0),
                Vector3::new(width, 0.0, width),
                0.2,
                width.mul_add(20.0, 1.0) as i32,
                particle,
            );
        }
        self.nibble
            .store(rand::rng().random_range(20..=40), Relaxed);
        self.set_biting(true);
    }

    /// A point on the water surface, `distance` blocks away from the hook.
    fn fish_position(&self, angle: f32, distance: f64) -> Vector3<f64> {
        let pos = self.entity.pos.load();
        Vector3::new(
            f64::from(angle.sin()).mul_add(distance, pos.x),
            pos.y.floor() + 1.0,
            f64::from(angle.cos()).mul_add(distance, pos.z),
        )
    }

    fn is_water_source(world: &World, surface: Vector3<f64>) -> bool {
        let pos = BlockPos::containing(surface.x, surface.y - 1.0, surface.z);
        let (fluid, state) = world.get_fluid_and_fluid_state(&pos);
        state.is_source && fluid.matches_type(&Fluid::WATER)
    }

    fn calculate_open_water(world: &World, block_pos: BlockPos) -> bool {
        let mut previous_layer = OpenWaterType::Invalid;
        for y in -1..=2 {
            let layer = Self::open_water_type_for_layer(world, block_pos, y);
            match layer {
                OpenWaterType::AboveWater if previous_layer == OpenWaterType::Invalid => {
                    return false;
                }
                OpenWaterType::InsideWater if previous_layer == OpenWaterType::AboveWater => {
                    return false;
                }
                OpenWaterType::Invalid => return false,
                _ => {}
            }
            previous_layer = layer;
        }
        true
    }

    fn open_water_type_for_layer(world: &World, center: BlockPos, y: i32) -> OpenWaterType {
        let corner = Self::open_water_type_for_block(world, center.offset(Vector3::new(-2, y, -2)));
        for x in -2..=2 {
            for z in -2..=2 {
                let pos = center.offset(Vector3::new(x, y, z));
                if Self::open_water_type_for_block(world, pos) != corner {
                    return OpenWaterType::Invalid;
                }
            }
        }
        corner
    }

    fn open_water_type_for_block(world: &World, pos: BlockPos) -> OpenWaterType {
        let (block, state) = world.get_block_and_state(&pos);
        if state.is_air() || block == &Block::LILY_PAD {
            return OpenWaterType::AboveWater;
        }
        let (fluid, fluid_state) = world.get_fluid_and_fluid_state(&pos);
        if fluid.matches_type(&Fluid::WATER)
            && fluid_state.is_source
            && state.get_block_collision_shapes().next().is_none()
        {
            OpenWaterType::InsideWater
        } else {
            OpenWaterType::Invalid
        }
    }
}

impl EntityBase for FishingBobberEntity {
    fn should_bounce_on_world_border(&self) -> bool {
        true
    }

    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.owner)
    }

    fn entity_bedrock_spawn_metadata(
        &self,
    ) -> Option<pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList> {
        let mut meta =
            pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList::new();
        meta.set(
            pumpkin_protocol::bedrock::client::set_actor_data::entity_data_key::OWNER,
            pumpkin_protocol::bedrock::client::set_actor_data::MetadataValue::Int64(i64::from(
                self.owner
                    .get(&self.entity.world.load())
                    .map_or(0, |owner| owner.get_entity().entity_id),
            )),
        );
        Some(meta)
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn can_use_portal(&self) -> bool {
        false
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    fn on_hit(&self, hit: ProjectileHit) {
        match hit {
            ProjectileHit::Entity { entity, .. } => {
                self.set_hooked_entity(Some(entity.get_entity()));
            }
            ProjectileHit::Block { hit_pos, .. } => {
                let entity = &self.entity;
                // Vanilla `HitResult.distanceTo` returns the squared distance.
                let distance = (hit_pos - entity.pos.load()).length_squared();
                entity
                    .velocity
                    .store(entity.velocity.load().normalize() * distance);
            }
        }
    }

    fn on_remove(&self, _reason: RemovalReason) {
        if let Some(owner) = self.player_owner(&self.entity.world.load()) {
            let _ =
                owner
                    .fishing_bobber
                    .compare_exchange(self.entity.entity_id, -1, Relaxed, Relaxed);
        }
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        let entity = &self.entity;
        entity.tick(caller, server);
        if entity.is_removed() {
            return;
        }
        self.owner.tick(entity);
        let world = entity.world.load_full();
        let Some(owner) = self.player_owner(&world) else {
            entity.remove();
            return;
        };
        if self.should_stop_fishing(&owner) {
            return;
        }

        if entity.on_ground.load(Relaxed) {
            if self.life.fetch_add(1, Relaxed) + 1 >= MAX_LIFE {
                entity.remove();
                return;
            }
        } else {
            self.life.store(0, Relaxed);
        }

        let block_pos = BlockPos::containing_vec(entity.pos.load());
        let (fluid, fluid_state) = world.get_fluid_and_fluid_state(&block_pos);
        let is_water = fluid.matches_type(&Fluid::WATER);
        let liquid_height = if is_water {
            world.get_fluid_height(&block_pos, fluid, &fluid_state)
        } else {
            0.0
        };

        match self.current_state.load() {
            FishHookState::Flying => {
                if self.hooked_entity_id.load().is_some() {
                    entity.velocity.store(Vector3::default());
                    self.current_state.store(FishHookState::HookedInEntity);
                    return;
                }
                if liquid_height > 0.0 {
                    entity
                        .velocity
                        .store(entity.velocity.load().multiply(0.3, 0.2, 0.3));
                    self.current_state.store(FishHookState::Bobbing);
                    return;
                }
                self.check_collision(caller, &world, server);
            }
            FishHookState::HookedInEntity => {
                match self
                    .hooked_entity(&world)
                    .filter(|hooked| hooked.can_interact_with_level())
                {
                    Some(hooked) => {
                        let hooked = hooked.get_entity();
                        let mut pos = hooked.pos.load();
                        pos.y = hooked.get_y(0.8);
                        entity.set_pos(pos);
                    }
                    None => {
                        self.set_hooked_entity(None);
                        self.current_state.store(FishHookState::Flying);
                    }
                }
                return;
            }
            FishHookState::Bobbing => self.bob(&world, block_pos, liquid_height),
        }

        if !is_water && !entity.on_ground.load(Relaxed) && self.hooked_entity_id.load().is_none() {
            let velocity = entity.velocity.load();
            entity.velocity.store(velocity.add_raw(0.0, -GRAVITY, 0.0));
        }

        entity.move_entity(caller, entity.velocity.load());
        entity.apply_effects_from_blocks(caller);
        update_rotation(entity, false);
        if self.current_state.load() == FishHookState::Flying
            && (entity.on_ground.load(Relaxed) || entity.horizontal_collision.load(Relaxed))
        {
            entity.velocity.store(Vector3::default());
        }
        entity.velocity.store(entity.velocity.load() * INERTIA);
    }
}
