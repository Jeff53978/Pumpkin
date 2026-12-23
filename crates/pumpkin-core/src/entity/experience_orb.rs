use core::f32;
use std::sync::{
    Arc,
    atomic::{AtomicI32, AtomicU32, Ordering},
};

use pumpkin_data::{damage::DamageType, entity::EntityType, tag, tracked_data};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_util::{
    math::{
        boundingbox::BoundingBox,
        vector3::{Axis, Vector3},
    },
    random::{RandomImpl, legacy_rand::LegacyRand},
};

use crate::{
    block::blocks::bubble_column::SURFACE_UPWARD_ACCELERATION,
    server::Server,
    world::{
        World,
        entity_islands::{self, AuditedReach},
    },
};

use super::{Entity, EntityBase, living::LivingEntity, player::Player, weak_slot::WeakSlot};

pub struct ExperienceOrbEntity {
    entity: Entity,
    value: AtomicU32,
    /// How many orbs of `value` this one holds, 0 once it was merged into another or used up.
    count: AtomicI32,
    health: AtomicI32,
    orb_age: AtomicI32,
    following_player: WeakSlot<Player>,
}

impl ExperienceOrbEntity {
    #[cfg(test)]
    pub(crate) fn experience_amount(&self) -> u32 {
        self.value.load(Ordering::Relaxed) * self.count.load(Ordering::Relaxed) as u32
    }

    const AIR_DRAG: f32 = 0.98;
    const LIFETIME: i32 = 6000;
    const ENTITY_SCAN_PERIOD: i32 = 20;
    const ORB_GROUPS_PER_AREA: i32 = 40;
    const ORB_MERGE_DISTANCE: f64 = 0.5;
    /// The most a player pulls an orb per tick.
    const MAX_FOLLOW_ACCELERATION: f64 = 0.1;
    const DEFAULT_HEALTH: i32 = 5;
    const DEFAULT_COUNT: i32 = 1;

    pub fn new(entity: Entity, amount: u32) -> Self {
        entity.yaw.store(rand::random::<f32>() * 360.0);
        Self {
            entity,
            value: AtomicU32::new(amount),
            count: AtomicI32::new(Self::DEFAULT_COUNT),
            health: AtomicI32::new(Self::DEFAULT_HEALTH),
            orb_age: AtomicI32::new(0),
            following_player: WeakSlot::new(),
        }
    }

    pub fn spawn(world: &Arc<World>, position: Vector3<f64>, amount: u32) {
        Self::spawn_with_direction(world, position, Vector3::new(0.0, 0.0, 0.0), amount);
    }

    /// Spawns one orb with the whole amount, where vanilla adds a `new ExperienceOrb` itself.
    pub fn spawn_single(world: &Arc<World>, position: Vector3<f64>, amount: u32) {
        let direction = Vector3::new(0.0, 0.0, 0.0);
        let orb = Self::new_with_direction(world, position, direction, amount);
        world.spawn_entity(Arc::new(orb));
    }

    fn new_with_direction(
        world: &Arc<World>,
        position: Vector3<f64>,
        direction: Vector3<f64>,
        amount: u32,
    ) -> Self {
        let entity = Entity::new(world.clone(), position, &EntityType::EXPERIENCE_ORB);
        let orb = Self::new(entity, amount);
        let mut velocity = Vector3::new(
            (rand::random::<f64>() * 0.2 - 0.1) * 2.0,
            rand::random::<f64>() * 0.2 * 2.0,
            (rand::random::<f64>() * 0.2 - 0.1) * 2.0,
        );
        if direction.length_squared() > 0.0 && direction.dot(&velocity) < 0.0 {
            velocity = velocity.multiply(-1.0, -1.0, -1.0);
        }
        let size = orb.entity.bounding_box.load().get_average_side_length();
        let offset = direction.normalize() * (size * 0.5);
        orb.entity.set_pos(position.add(&offset));
        orb.entity.set_velocity(velocity);
        if !world.is_space_empty(orb.entity.bounding_box.load()) {
            orb.unstuck_if_possible(size);
        }
        orb
    }

    fn unstuck_if_possible(&self, max_distance: f64) {
        let bounding_box = self.entity.bounding_box.load();
        let size = bounding_box.max - bounding_box.min;
        let center = (bounding_box.min + bounding_box.max) * 0.5;
        let half_distance = Vector3::new(max_distance, max_distance, max_distance) * 0.5;
        let allowed_centers = BoundingBox {
            min: center - half_distance,
            max: center + half_distance,
        };
        let world = self.entity.world.load();
        let (mut collisions, _) =
            world.get_block_collisions(allowed_centers.expand(size.x, size.y, size.z), self);
        {
            let border = world
                .worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let half = border.new_diameter * 0.5;
            let epsilon = f64::from(1.0e-5f32);
            collisions.retain(|shape| {
                shape.min.x >= border.center_x - half
                    && shape.max.x - epsilon < border.center_x + half
                    && shape.min.z >= border.center_z - half
                    && shape.max.z - epsilon < border.center_z + half
            });
        };
        let expanded_collisions = collisions
            .into_iter()
            .map(|shape| shape.expand(size.x * 0.5, size.y * 0.5, size.z * 0.5));
        if let Some(position) = closest_free_center(allowed_centers, center, expanded_collisions) {
            self.entity
                .set_pos(position.add_raw(0.0, -size.y * 0.5, 0.0));
        }
    }

    pub fn spawn_with_direction(
        world: &Arc<World>,
        position: Vector3<f64>,
        direction: Vector3<f64>,
        amount: u32,
    ) {
        let mut amount = amount;
        while amount > 0 {
            let i = Self::round_to_orb_size(amount);
            amount -= i;
            if Self::try_merge_to_existing(world, position, i) {
                continue;
            }
            let orb = Arc::new(Self::new_with_direction(world, position, direction, i));
            world.spawn_entity(orb);
        }
    }

    /// Vanilla `ExperienceOrb.tryMergeToExisting`.
    fn try_merge_to_existing(world: &World, position: Vector3<f64>, value: u32) -> bool {
        let half = Vector3::new(0.5, 0.5, 0.5);
        let area = BoundingBox {
            min: position - half,
            max: position + half,
        };
        let id = rand::random_range(0..Self::ORB_GROUPS_PER_AREA);
        world
            .get_entities_of_type_at_box(&area, |kind| kind == &EntityType::EXPERIENCE_ORB)
            .iter()
            .filter_map(|entity| entity.cast_any().downcast_ref::<Self>())
            .find(|orb| orb.can_merge(id, value))
            .is_some_and(Self::add_one)
    }

    fn can_merge(&self, id: i32, value: u32) -> bool {
        !self.entity.is_removed()
            && (self.entity.entity_id - id) % Self::ORB_GROUPS_PER_AREA == 0
            && self.value.load(Ordering::Relaxed) == value
    }

    /// Fails when the orb was used up in the meantime, so its experience is never lost.
    fn add_one(&self) -> bool {
        let added = self
            .count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count > 0).then(|| count.saturating_add(1))
            })
            .is_ok();
        if added {
            self.orb_age.store(0, Ordering::Relaxed);
        }
        added
    }

    /// Vanilla `ExperienceOrb.scanForMerges`.
    fn scan_for_merges(&self) {
        let entity = &self.entity;
        if entity.is_removed() {
            return;
        }
        let area = entity.bounding_box.load().expand(
            Self::ORB_MERGE_DISTANCE,
            Self::ORB_MERGE_DISTANCE,
            Self::ORB_MERGE_DISTANCE,
        );
        let value = self.value.load(Ordering::Relaxed);
        let world = entity.world.load();
        for other in
            world.get_entities_of_type_at_box(&area, |kind| kind == &EntityType::EXPERIENCE_ORB)
        {
            if let Some(orb) = other.cast_any().downcast_ref::<Self>()
                && orb.entity.entity_id != entity.entity_id
                && orb.can_merge(entity.entity_id, value)
            {
                self.merge(orb);
            }
        }
    }

    fn merge(&self, orb: &Self) {
        self.count
            .fetch_add(orb.count.swap(0, Ordering::AcqRel), Ordering::AcqRel);
        self.orb_age
            .fetch_min(orb.orb_age.load(Ordering::Relaxed), Ordering::Relaxed);
        orb.entity.remove();
    }

    /// Vanilla `ExperienceOrb.followNearbyPlayer`
    /// accelerate towards a player within 8 blocks.
    fn follow_nearby_player(&self) {
        let entity = &self.entity;
        let pos = entity.pos.load();
        let lost = self.following_player.get().is_none_or(|player| {
            player.get_entity().is_removed()
                || player.is_spectator()
                || player.get_entity().pos.load().squared_distance_to_vec(&pos) > 64.0
        });
        if lost {
            let nearest = entity.world.load().get_nearest_player(pos, 8.0, |player| {
                !player.is_spectator() && !player.living_entity.is_dead_or_dying()
            });
            match nearest {
                Some(player) => self.following_player.set(&player),
                None => self.following_player.clear(),
            }
        }
        let Some(player) = self.following_player.get() else {
            return;
        };

        let target = player.get_entity();
        let target_pos = target
            .pos
            .load()
            .add_raw(0.0, target.get_eye_height() / 2.0, 0.0);
        let delta = target_pos.sub(&pos);
        let power = 1.0 - delta.length() / 8.0;
        entity.velocity.store(
            entity.velocity.load()
                + delta.normalize() * (power * power * Self::MAX_FOLLOW_ACCELERATION),
        );
        entity.velocity_dirty.store(true, Ordering::SeqCst);
    }

    /// The jump out of lava, rolled like the client does.
    fn lava_bounce(&self, world: &World) -> Vector3<f64> {
        let (_, least_significant_bits) = self.entity.entity_uuid.as_u64_pair();
        let mut random =
            LegacyRand::from_seed(least_significant_bits ^ world.get_world_age() as u64);
        let x = (random.next_f32() - random.next_f32()) * 0.2;
        let z = (random.next_f32() - random.next_f32()) * 0.2;
        Vector3::new(f64::from(x), f64::from(0.2f32), f64::from(z))
    }

    const fn round_to_orb_size(value: u32) -> u32 {
        if value >= 2477 {
            2477
        } else if value >= 1237 {
            1237
        } else if value >= 617 {
            617
        } else if value >= 307 {
            307
        } else if value >= 149 {
            149
        } else if value >= 73 {
            73
        } else if value >= 37 {
            37
        } else if value >= 17 {
            17
        } else if value >= 7 {
            7
        } else if value >= 3 {
            3
        } else {
            1
        }
    }
}

fn closest_free_center(
    allowed_centers: BoundingBox,
    center: Vector3<f64>,
    collisions: impl Iterator<Item = BoundingBox>,
) -> Option<Vector3<f64>> {
    // Subtract expanded collision boxes, matching vanilla's ONLY_FIRST shape operation.
    let mut free_boxes = vec![allowed_centers];
    for collision in collisions {
        let mut remaining = Vec::new();
        for mut free in free_boxes {
            if !free.intersects(&collision) {
                remaining.push(free);
                continue;
            }
            for axis in [Axis::X, Axis::Y, Axis::Z] {
                if free.min.get_axis(axis) < collision.min.get_axis(axis) {
                    let mut piece = free;
                    piece.max.set_axis(axis, collision.min.get_axis(axis));
                    remaining.push(piece);
                    free.min.set_axis(axis, collision.min.get_axis(axis));
                }
                if free.max.get_axis(axis) > collision.max.get_axis(axis) {
                    let mut piece = free;
                    piece.min.set_axis(axis, collision.max.get_axis(axis));
                    remaining.push(piece);
                    free.max.set_axis(axis, collision.max.get_axis(axis));
                }
            }
        }
        free_boxes = remaining;
    }
    free_boxes
        .into_iter()
        .map(|free| {
            Vector3::new(
                center.x.clamp(free.min.x, free.max.x),
                center.y.clamp(free.min.y, free.max.y),
                center.z.clamp(free.min.z, free.max.z),
            )
        })
        .min_by(|a, b| {
            a.squared_distance_to_vec(&center)
                .total_cmp(&b.squared_distance_to_vec(&center))
        })
}

impl EntityBase for ExperienceOrbEntity {
    /// Vanilla `ExperienceOrb.doWaterSplashEffect` does nothing.
    fn do_water_splash_effect(&self, _caller: &dyn EntityBase) {}

    fn audited_reach(&self) -> Option<AuditedReach> {
        let entity = &self.entity;
        let world = entity.world.load();
        // The push out of blocks also covers a lava bounce.
        let pushes = super::MAX_PUSH_OUT_SPEED
            + Self::MAX_FOLLOW_ACCELERATION
            + super::max_fluid_push_speed(world.dimension.fast_lava);
        let velocity = entity.velocity.load();
        let mut reach = AuditedReach {
            bounding_box: entity.bounding_box.load(),
            motion: (
                velocity.x.hypot(velocity.z) + pushes,
                velocity.y.abs() + self.get_gravity() + SURFACE_UPWARD_ACCELERATION + pushes,
            ),
            // The tick count goes up before the tick that scans for merges.
            entities: if entity.tick_count.load(Ordering::Relaxed) % Self::ENTITY_SCAN_PERIOD == 0 {
                Self::ORB_MERGE_DISTANCE
            } else {
                0.0
            },
            players: 0.0,
            block_reads: 1.0,
            route: None,
            changes_blocks: false,
            global: false,
            links: entity_islands::links_of(self),
        };
        reach.scan_contact_blocks(&world);
        Some(reach)
    }

    fn init_data_tracker(&self) {
        self.entity.set_synced_data(
            tracked_data::experience_orb::DATA_VALUE,
            VarInt(self.value.load(Ordering::Relaxed) as i32),
        );
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_short("Health", self.health.load(Ordering::Relaxed) as i16);
        nbt.put_short("Age", self.orb_age.load(Ordering::Relaxed) as i16);
        nbt.put_short("Value", self.value.load(Ordering::Relaxed) as i16);
        nbt.put_int("Count", self.count.load(Ordering::Relaxed));
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        self.health.store(
            nbt.get_numeric_short("Health")
                .map_or(Self::DEFAULT_HEALTH, i32::from),
            Ordering::Relaxed,
        );
        self.orb_age.store(
            nbt.get_numeric_short("Age").map_or(0, i32::from),
            Ordering::Relaxed,
        );
        let value = nbt.get_numeric_short("Value").unwrap_or(0);
        self.value
            .store(u32::try_from(value).unwrap_or(0), Ordering::Relaxed);
        self.count.store(
            nbt.get_numeric_int("Count")
                .filter(|count| *count > 0)
                .unwrap_or(Self::DEFAULT_COUNT),
            Ordering::Relaxed,
        );
        self.init_data_tracker();
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        let entity = &self.entity;
        entity.tick(caller, server);
        let world = entity.world.load_full();
        let is_colliding = |bounding_box: BoundingBox| {
            !world.is_space_empty(bounding_box.expand(-1.0e-7, -1.0e-7, -1.0e-7))
        };
        let bounding_box = entity.bounding_box.load();
        let mut velo = entity.velocity.load();

        let colliding = is_colliding(bounding_box);
        if entity.is_submerged_in_water() {
            // Vanilla `setUnderwaterMovement`.
            let drag = f64::from(0.99f32);
            velo = Vector3::new(
                velo.x * drag,
                (velo.y + f64::from(5.0e-4f32)).min(f64::from(0.06f32)),
                velo.z * drag,
            );
        } else if !colliding {
            velo.y -= self.get_gravity();
        }
        if world.fluid_state_has_tag(&entity.block_pos.load(), &tag::Fluid::MINECRAFT_LAVA) {
            velo = self.lava_bounce(&world);
            entity.velocity_dirty.store(true, Ordering::Relaxed);
        }

        entity.velocity.store(velo);
        if entity.tick_count.load(Ordering::Relaxed) % Self::ENTITY_SCAN_PERIOD == 1 {
            self.scan_for_merges();
        }
        self.follow_nearby_player();
        if colliding
            && self.following_player.get().is_none()
            && is_colliding(bounding_box.shift(entity.velocity.load()))
        {
            let pos = entity.pos.load();
            entity.push_out_of_blocks(Vector3::new(
                pos.x,
                f64::midpoint(bounding_box.min.y, bounding_box.max.y),
                pos.z,
            ));
            entity.velocity_dirty.store(true, Ordering::Relaxed);
        }
        let velo = entity.velocity.load();

        entity.move_entity(caller, velo);

        entity.apply_effects_from_blocks(caller);

        let on_ground = entity.on_ground.load(Ordering::Relaxed);
        let mut friction = Self::AIR_DRAG;
        if on_ground {
            let pos = entity.get_on_pos_with_offset(0.999_999);
            let block = entity.world.load().get_block(&pos);
            friction *= block.slipperiness;
        }
        let mut velocity = entity.velocity.load() * f64::from(friction);
        if on_ground && velo.y < -self.get_gravity() {
            velocity.y = -velo.y * 0.4;
        }
        entity.velocity.store(velocity);

        let age = self.orb_age.fetch_add(1, Ordering::Relaxed) + 1;
        if age >= Self::LIFETIME {
            entity.remove();
        }
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn receives_player_touch(&self) -> bool {
        true
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        amount: f32,
        damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        _source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        if self.entity.is_invulnerable_to(&damage_type, cause) {
            return false;
        }

        let event_world = self.entity.world.load_full();
        let mut event = crate::plugin::api::events::entity::entity_damage::EntityDamageEvent::new(
            event_world.clone(),
            self.entity.entity_id,
            damage_type,
            amount,
        );
        if let Some(server) = event_world.server.upgrade() {
            event = server.plugin_manager.fire_blocking(&server, event);
        }
        if event.cancelled {
            return false;
        }
        if !event.damage.is_finite() || event.damage <= 0.0 {
            return false;
        }

        self.entity.velocity_dirty.store(true, Ordering::Relaxed);
        let mut health = self.health.load(Ordering::Relaxed);
        loop {
            let remaining = (health as f32 - event.damage) as i32;
            match self.health.compare_exchange_weak(
                health,
                remaining,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if remaining <= 0 {
                        self.entity.remove();
                    }
                    return true;
                }
                Err(current) => health = current,
            }
        }
    }

    fn on_player_collision(&self, player: &Arc<Player>) {
        let can_pickup = if let Ok(mut delay) = player.experience_pick_up_delay.try_lock()
            && *delay == 0
        {
            *delay = 2;
            true
        } else {
            false
        };
        if can_pickup {
            player.living_entity.pickup(&self.entity, 1);
            if self.count.fetch_sub(1, Ordering::AcqRel) <= 1 {
                self.entity.remove();
            }
            let amount = i32::try_from(self.value.load(Ordering::Relaxed)).unwrap_or(i32::MAX);
            let remaining = player.apply_mending_from_xp(amount);
            if remaining > 0 {
                player.add_experience_points(remaining);
            }
        }
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }
    fn get_gravity(&self) -> f64 {
        0.03
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unstuck_selects_nearest_free_center_and_leaves_enclosed_orbs_in_place() {
        let allowed = BoundingBox {
            min: Vector3::new(0.0, 0.0, 0.0),
            max: Vector3::new(1.0, 1.0, 1.0),
        };
        let center = Vector3::new(0.5, 0.5, 0.5);
        let wall = BoundingBox {
            min: Vector3::new(-1.0, -1.0, -1.0),
            max: Vector3::new(0.75, 2.0, 2.0),
        };
        let floor = BoundingBox {
            min: Vector3::new(-1.0, -1.0, -1.0),
            max: Vector3::new(2.0, 0.625, 2.0),
        };
        assert_eq!(
            closest_free_center(allowed, center, [wall, floor].into_iter()),
            Some(Vector3::new(0.75, 0.625, 0.5))
        );
        assert_eq!(
            closest_free_center(allowed, center, [allowed].into_iter()),
            None
        );
    }
}
