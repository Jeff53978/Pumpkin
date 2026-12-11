use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam::atomic::AtomicCell;

use crate::entity::default_push;
use crate::entity::player::Player;
use crate::entity::vehicle::minecart::container::{self, MinecartInventory};
use crate::entity::vehicle::minecart::{AbstractMinecart, pushable_by};
use crate::entity::{Entity, EntityBase, living::LivingEntity};
use crate::server::Server;
use crate::world::World;
use crate::world::game_event::GameEventContext;
use pumpkin_data::tag::{self, Taggable};

use pumpkin_data::Block;
use pumpkin_data::damage::DamageType;
use pumpkin_data::data_component_impl::CustomNameImpl;
use pumpkin_data::entity::EntityType;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::translation;
use pumpkin_inventory::Inventory;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::java::client::play::Metadata;
use pumpkin_util::GameMode;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;

use crate::entity::vehicle::vehicle::VehicleEntity;

const FRONT_SEAT_OFFSET: f32 = 0.2;
const BACK_SEAT_OFFSET: f32 = -0.6;
const ANIMAL_SEAT_SHIFT: f32 = 0.2;
const CHEST_BOAT_CONTAINER_SIZE: usize = 27;

#[must_use]
pub const fn is_chest_boat(entity_type: &EntityType) -> bool {
    entity_type.id == EntityType::ACACIA_CHEST_BOAT.id
        || entity_type.id == EntityType::BAMBOO_CHEST_RAFT.id
        || entity_type.id == EntityType::BIRCH_CHEST_BOAT.id
        || entity_type.id == EntityType::CHERRY_CHEST_BOAT.id
        || entity_type.id == EntityType::DARK_OAK_CHEST_BOAT.id
        || entity_type.id == EntityType::JUNGLE_CHEST_BOAT.id
        || entity_type.id == EntityType::MANGROVE_CHEST_BOAT.id
        || entity_type.id == EntityType::OAK_CHEST_BOAT.id
        || entity_type.id == EntityType::PALE_OAK_CHEST_BOAT.id
        || entity_type.id == EntityType::POPLAR_CHEST_BOAT.id
        || entity_type.id == EntityType::SPRUCE_CHEST_BOAT.id
}

/// Vanilla `AbstractBoat.Status`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoatStatus {
    InWater,
    UnderWater,
    UnderFlowingWater,
    OnLand,
    InAir,
}

/// Vanilla `AbstractBoat.outOfControlTicks` limit before the passengers are thrown out.
const OUT_OF_CONTROL_TICKS_LIMIT: f32 = 60.0;
/// Vanilla `AbstractBoat.getDefaultGravity`.
const BOAT_GRAVITY: f64 = 0.04;

pub struct BoatEntity {
    pub vehicle: VehicleEntity,
    ticks_underwater: AtomicCell<f32>,
    status: AtomicCell<BoatStatus>,
    old_status: AtomicCell<BoatStatus>,
    water_level: AtomicCell<f64>,
    land_friction: AtomicCell<f32>,
    last_yd: AtomicCell<f64>,
    left_paddle_moving: AtomicBool,
    right_paddle_moving: AtomicBool,
    inventory: Option<Arc<MinecartInventory>>,
}

impl BoatEntity {
    /// The end of vanilla `AbstractBoat.tick`: a mob that fits climbs aboard (unless a player
    /// steers), everything else is pushed.
    fn push_and_board_entities(&self, caller: &dyn EntityBase, world: &World) {
        let entity = &self.vehicle.entity;
        let area = entity.bounding_box.load().expand(0.2, -0.01, 0.2);
        let own_team = caller.get_team();
        let others: Vec<_> = world
            .get_all_at_box(&area)
            .into_iter()
            .filter(|other| pushable_by(entity.entity_id, own_team.as_ref(), other.as_ref()))
            .collect();
        if others.is_empty() {
            return;
        }
        let player_drives = entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .is_some_and(|passenger| passenger.get_player().is_some());
        let width = f64::from(entity.entity_dimension.load().width);
        for other in others {
            let other_entity = other.get_entity();
            if entity.has_passenger(other_entity.entity_id) {
                continue;
            }
            let has_room = entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
                < self.max_passengers();
            if !player_drives
                && has_room
                && !other.is_passenger()
                && f64::from(other_entity.entity_dimension.load().width) < width
                && other.get_living_entity().is_some()
                && !other_entity
                    .entity_type
                    .has_tag(&tag::EntityType::MINECRAFT_CANNOT_BE_PUSHED_ONTO_BOATS)
                && AbstractMinecart::start_riding(entity, world, other.clone())
            {
                continue;
            }
            caller.push(other.as_ref());
        }
    }

    #[must_use]
    pub fn new(mut entity: Entity) -> Self {
        entity.blocks_building = true;
        let inventory = is_chest_boat(entity.entity_type)
            .then(|| Arc::new(MinecartInventory::new(CHEST_BOAT_CONTAINER_SIZE)));
        Self {
            vehicle: VehicleEntity::new(entity),
            ticks_underwater: AtomicCell::new(0.0),
            status: AtomicCell::new(BoatStatus::InAir),
            old_status: AtomicCell::new(BoatStatus::InAir),
            water_level: AtomicCell::new(0.0),
            land_friction: AtomicCell::new(0.0),
            last_yd: AtomicCell::new(0.0),
            left_paddle_moving: AtomicBool::new(false),
            right_paddle_moving: AtomicBool::new(false),
            inventory,
        }
    }

    const fn max_passengers(&self) -> usize {
        if self.inventory.is_some() { 1 } else { 2 }
    }

    pub fn open_custom_inventory_screen(&self, player: &Arc<Player>) -> bool {
        let Some(inventory) = &self.inventory else {
            return false;
        };
        let entity_type = self.vehicle.entity.entity_type;
        let bedrock_key = if entity_type.id == EntityType::BAMBOO_CHEST_RAFT.id {
            translation::bedrock::ENTITY_CHEST_RAFT_NAME
        } else {
            translation::bedrock::ENTITY_CHEST_BOAT_NAME
        };
        let title = TextComponent::translate_cross(
            format!("entity.minecraft.{}", entity_type.resource_name),
            bedrock_key,
            [],
        );
        let opened = container::open(&self.vehicle.entity, player, inventory, title, false);
        if opened {
            let world = self.vehicle.entity.world.load();
            world.emit_game_event_with_context(
                GameEvent::ContainerOpen.name(),
                self.vehicle.entity.pos.load(),
                &GameEventContext {
                    source_entity: Some(player.as_ref()),
                },
            );
        }
        opened
    }

    /// Vanilla `AbstractBoat.isUnderwater`.
    fn is_underwater_status(&self, world: &World) -> Option<BoatStatus> {
        let aabb = self.vehicle.entity.bounding_box.load();
        let max_y = aabb.max.y + 0.001;
        let mut under_water = false;
        for x in (aabb.min.x.floor() as i32)..(aabb.max.x.ceil() as i32) {
            for y in (aabb.max.y.floor() as i32)..(max_y.ceil() as i32) {
                for z in (aabb.min.z.floor() as i32)..(aabb.max.z.ceil() as i32) {
                    let pos = BlockPos::new(x, y, z);
                    let (fluid, state) = world.get_fluid_and_fluid_state(&pos);
                    if fluid.matches_type(&Fluid::WATER)
                        && !state.is_empty
                        && max_y
                            < f64::from(y) + f64::from(world.get_fluid_height(&pos, fluid, &state))
                    {
                        if !state.is_source {
                            return Some(BoatStatus::UnderFlowingWater);
                        }
                        under_water = true;
                    }
                }
            }
        }
        under_water.then_some(BoatStatus::UnderWater)
    }

    /// Vanilla `AbstractBoat.checkInWater`.
    fn check_in_water(&self, world: &World) -> bool {
        let bb = self.vehicle.entity.bounding_box.load();
        let mut in_water = false;
        let mut water_level = -f64::MAX;
        for x in (bb.min.x.floor() as i32)..(bb.max.x.ceil() as i32) {
            for y in (bb.min.y.floor() as i32)..((bb.min.y + 0.001).ceil() as i32) {
                for z in (bb.min.z.floor() as i32)..(bb.max.z.ceil() as i32) {
                    let pos = BlockPos::new(x, y, z);
                    let (fluid, state) = world.get_fluid_and_fluid_state(&pos);
                    if fluid.matches_type(&Fluid::WATER) && !state.is_empty {
                        let height =
                            f64::from(y) + f64::from(world.get_fluid_height(&pos, fluid, &state));
                        water_level = water_level.max(height);
                        in_water |= bb.min.y < height;
                    }
                }
            }
        }
        self.water_level.store(water_level);
        in_water
    }

    /// Vanilla `AbstractBoat.getGroundFriction`.
    fn get_ground_friction(&self, world: &World) -> f32 {
        let bb = self.vehicle.entity.bounding_box.load();
        let area = BoundingBox::new(
            Vector3::new(bb.min.x, bb.min.y - 0.001, bb.min.z),
            Vector3::new(bb.max.x, bb.min.y, bb.max.z),
        );
        let x0 = area.min.x.floor() as i32 - 1;
        let x1 = area.max.x.ceil() as i32 + 1;
        let y0 = area.min.y.floor() as i32 - 1;
        let y1 = area.max.y.ceil() as i32 + 1;
        let z0 = area.min.z.floor() as i32 - 1;
        let z1 = area.max.z.ceil() as i32 + 1;
        let mut friction = 0.0f32;
        let mut count = 0;
        for x in x0..x1 {
            for z in z0..z1 {
                let edges = i32::from(x == x0 || x == x1 - 1) + i32::from(z == z0 || z == z1 - 1);
                if edges == 2 {
                    continue;
                }
                for y in y0..y1 {
                    if edges > 0 && (y == y0 || y == y1 - 1) {
                        continue;
                    }
                    let pos = BlockPos::new(x, y, z);
                    let (block, state) = world.get_block_and_state(&pos);
                    if block == &Block::LILY_PAD {
                        continue;
                    }
                    if state
                        .get_block_collision_shapes_at(&pos)
                        .any(|shape| shape.at_pos(pos).intersects(&area))
                    {
                        friction += block.slipperiness;
                        count += 1;
                    }
                }
            }
        }
        friction / count as f32
    }

    /// Vanilla `AbstractBoat.getStatus`.
    fn compute_status(&self, world: &World) -> BoatStatus {
        if let Some(status) = self.is_underwater_status(world) {
            self.water_level
                .store(self.vehicle.entity.bounding_box.load().max.y);
            return status;
        }
        if self.check_in_water(world) {
            return BoatStatus::InWater;
        }
        let friction = self.get_ground_friction(world);
        if friction > 0.0 {
            self.land_friction.store(friction);
            BoatStatus::OnLand
        } else {
            BoatStatus::InAir
        }
    }

    /// Vanilla `AbstractBoat.getWaterLevelAbove`.
    fn get_water_level_above(&self, world: &World) -> f64 {
        let aabb = self.vehicle.entity.bounding_box.load();
        let y_end = (aabb.max.y - self.last_yd.load()).ceil() as i32;
        for y in (aabb.max.y.floor() as i32)..y_end {
            let mut block_height = 0.0f32;
            let mut last = BlockPos::new(0, y, 0);
            'column: for x in (aabb.min.x.floor() as i32)..(aabb.max.x.ceil() as i32) {
                for z in (aabb.min.z.floor() as i32)..(aabb.max.z.ceil() as i32) {
                    let pos = BlockPos::new(x, y, z);
                    last = pos;
                    let (fluid, state) = world.get_fluid_and_fluid_state(&pos);
                    if fluid.matches_type(&Fluid::WATER) && !state.is_empty {
                        block_height =
                            block_height.max(world.get_fluid_height(&pos, fluid, &state));
                    }
                    if block_height >= 1.0 {
                        break 'column;
                    }
                }
            }
            if block_height < 1.0 {
                return f64::from(last.0.y) + f64::from(block_height);
            }
        }
        f64::from(y_end) + 1.0
    }

    /// Vanilla `AbstractBoat.floatBoat`.
    fn float_boat(&self, caller: &dyn EntityBase, world: &World) {
        let entity = &self.vehicle.entity;
        let mut vspeed = if entity.has_no_gravity() {
            0.0
        } else {
            -BOAT_GRAVITY
        };
        let mut buoyancy = 0.0;
        let status = self.status.load();
        let old_status = self.old_status.load();
        if old_status == BoatStatus::InAir
            && status != BoatStatus::InAir
            && status != BoatStatus::OnLand
        {
            let height = f64::from(entity.entity_dimension.load().height);
            self.water_level.store(entity.pos.load().y + height);
            let target_y = self.get_water_level_above(world) - height + 0.101;
            let pos = entity.pos.load();
            let moved = entity
                .bounding_box
                .load()
                .shift(Vector3::new(0.0, target_y - pos.y, 0.0));
            if world.no_collision(caller, moved) {
                entity.set_pos(Vector3::new(pos.x, target_y, pos.z));
                let velocity = entity.velocity.load();
                entity
                    .velocity
                    .store(Vector3::new(velocity.x, 0.0, velocity.z));
                self.last_yd.store(0.0);
            }
            self.status.store(BoatStatus::InWater);
            return;
        }
        let inv_friction;
        match status {
            BoatStatus::InWater => {
                let height = f64::from(entity.entity_dimension.load().height);
                buoyancy = (self.water_level.load() - entity.pos.load().y) / height;
                inv_friction = 0.9;
            }
            BoatStatus::UnderFlowingWater => {
                vspeed = -7.0E-4;
                inv_friction = 0.9;
            }
            BoatStatus::UnderWater => {
                buoyancy = f64::from(0.01f32);
                inv_friction = 0.45;
            }
            BoatStatus::InAir => inv_friction = 0.9,
            BoatStatus::OnLand => {
                inv_friction = self.land_friction.load();
                if entity
                    .passengers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .first()
                    .is_some_and(|passenger| passenger.get_player().is_some())
                {
                    self.land_friction.store(inv_friction / 2.0);
                }
            }
        }
        let friction = f64::from(inv_friction);
        let velocity = entity.velocity.load();
        let mut velocity = Vector3::new(
            velocity.x * friction,
            velocity.y + vspeed,
            velocity.z * friction,
        );
        if buoyancy > 0.0 {
            velocity.y = (velocity.y + buoyancy * (BOAT_GRAVITY / 0.65)) * 0.75;
        }
        entity.velocity.store(velocity);
    }

    pub fn set_paddles(&self, left: bool, right: bool) {
        self.left_paddle_moving.store(left, Ordering::Relaxed);
        self.right_paddle_moving.store(right, Ordering::Relaxed);

        self.vehicle.entity.send_meta_data(
            &[
                Metadata::new(pumpkin_data::tracked_data::boat::ID_PADDLE_LEFT, left),
                Metadata::new(pumpkin_data::tracked_data::boat::ID_PADDLE_RIGHT, right),
            ],
            None,
        );
    }
}

impl EntityBase for BoatEntity {
    fn get_gravity(&self) -> f64 {
        super::DEFAULT_GRAVITY
    }

    fn passenger_attachment_point(
        &self,
        passenger: &dyn EntityBase,
        index: usize,
    ) -> Option<Vector3<f64>> {
        let entity = self.get_entity();
        let seats = entity.entity_type.boat?;
        let mut offset = seats.single_passenger_x_offset;
        let passenger_count = entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        if passenger_count > 1 {
            offset = if index == 0 {
                FRONT_SEAT_OFFSET
            } else {
                BACK_SEAT_OFFSET
            };
            if passenger
                .get_mob()
                .and_then(|mob| mob.as_animal())
                .is_some()
            {
                offset += ANIMAL_SEAT_SHIFT;
            }
        }
        Some(crate::entity::attachment_point(
            [0.0, seats.ride_height, f64::from(offset)],
            1.0,
            entity.yaw.load(),
        ))
    }

    fn get_controlling_passenger(&self) -> Option<Arc<dyn EntityBase>> {
        self.get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .filter(|passenger| passenger.get_living_entity().is_some())
            .cloned()
    }

    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        if let Some(inventory) = &self.inventory {
            inventory.write_nbt(nbt);
        }
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        if let Some(inventory) = &self.inventory {
            inventory.read_nbt(nbt);
        }
    }

    fn dismount_location_for_passenger(&self, passenger: &dyn EntityBase) -> Vector3<f64> {
        crate::entity::dismount_helper::boat_dismount_location(&self.vehicle.entity, passenger)
    }

    /// Vanilla `AbstractBoat.checkFallDamage`: no `fallOn`, water below stops the fall.
    fn check_fall_damage(&self, caller: &dyn EntityBase, y_motion: f64, on_ground: bool) {
        let entity = &self.vehicle.entity;
        if caller.is_passenger() {
            return;
        }
        if on_ground {
            entity.fall_distance.store(0.0);
            return;
        }
        let water_below = entity.world.load().fluid_state_has_tag(
            &entity.block_pos.load().down(),
            &pumpkin_data::tag::Fluid::MINECRAFT_WATER,
        );
        if !water_below && y_motion < 0.0 {
            entity
                .fall_distance
                .store(entity.fall_distance.load() - f64::from(y_motion as f32));
        }
    }

    fn get_entity(&self) -> &Entity {
        &self.vehicle.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn has_container_inventory(&self) -> bool {
        self.inventory.is_some()
    }

    fn get_container_inventory(&self) -> Option<Arc<dyn Inventory>> {
        let container = self.inventory.as_ref()?;
        if container.has_loot_table() {
            let world = self.vehicle.entity.world.load();
            container.unpack_loot(&crate::world::loot::LootContextParameters {
                world: Some(&world),
                position: Some(self.vehicle.entity.pos.load()),
                ..Default::default()
            });
        }
        Some(container.clone() as Arc<dyn Inventory>)
    }

    fn tick(&self, caller: &dyn EntityBase, _server: &Server) {
        let entity = &self.vehicle.entity;
        let world = entity.world.load();
        // Vanilla `AbstractBoat.tick`: the status first, then the physics unless a player drives.
        self.old_status.store(self.status.load());
        self.status.store(self.compute_status(&world));
        if matches!(
            self.status.load(),
            BoatStatus::UnderWater | BoatStatus::UnderFlowingWater
        ) {
            self.ticks_underwater
                .store(self.ticks_underwater.load() + 1.0);
        } else {
            self.ticks_underwater.store(0.0);
        }
        if self.ticks_underwater.load() >= OUT_OF_CONTROL_TICKS_LIMIT {
            let passengers: Vec<i32> = entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|passenger| passenger.get_entity().entity_id)
                .collect();
            for passenger in passengers {
                entity.remove_passenger(passenger);
            }
        }

        entity.update_last_pos();
        self.vehicle.tick();
        // Vanilla `Entity.baseTick` reads the fluids the boat is in before anything uses them.
        entity.update_fluid_state(caller);

        let player_drives = entity
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .is_some_and(|passenger| passenger.get_player().is_some());
        if !player_drives {
            self.set_paddles(false, false);
            self.float_boat(caller, &world);
            let velocity = entity.velocity.load();
            self.last_yd.store(velocity.y);
            entity.move_entity(caller, velocity);
        }

        // Vanilla `AbstractBoat.tick` runs `applyEffectsFromBlocks` twice (cactus, fire, ...).
        entity.tick_block_collisions(caller);
        entity.tick_block_collisions(caller);
        // Vanilla `Entity.baseTick` runs `lavaHurt` for every entity in lava.
        if entity
            .touching_lava
            .load(std::sync::atomic::Ordering::SeqCst)
            && !entity.is_fire_immune()
        {
            caller.set_on_fire_for(15.0);
            caller.damage(caller, 4.0, DamageType::LAVA);
        }
        self.push_and_board_entities(caller, &world);
    }

    fn can_hit(&self) -> bool {
        self.vehicle.entity.is_alive()
    }

    fn is_collidable(&self, _entity: Option<&dyn EntityBase>) -> bool {
        true
    }

    fn max_passengers(&self) -> usize {
        self.max_passengers()
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        amount: f32,
        _damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        let creative = source
            .and_then(EntityBase::get_player)
            .is_some_and(|player| player.gamemode.load() == GameMode::Creative);
        let will_break = self.vehicle.entity.is_alive()
            && (creative || self.vehicle.get_damage() + amount * 10.0 > 40.0);

        let damaged = self.vehicle.damage_with_context(amount, source);

        if will_break && !creative && self.vehicle.entity.is_removed() {
            let world = self.vehicle.entity.world.load();
            if world.level_info.load().game_rules.entity_drops {
                let position = self.vehicle.entity.block_pos.load();
                if let Some(container) = &self.inventory
                    && container.claim_drops()
                {
                    container.unpack_loot(&crate::world::loot::LootContextParameters {
                        world: Some(&world),
                        position: Some(self.vehicle.entity.pos.load()),
                        ..Default::default()
                    });
                    let inventory: Arc<dyn Inventory> = container.clone();
                    world.scatter_inventory(&position, &inventory);
                }
                if let Some(item) =
                    Item::from_registry_key(self.vehicle.entity.entity_type.resource_name)
                {
                    let mut stack = ItemStack::new(1, item);
                    if let Some(custom_name) = self.vehicle.entity.custom_name.load().as_ref() {
                        stack.set_data_component(CustomNameImpl {
                            name: custom_name.clone(),
                        });
                    }
                    world.drop_stack(&position, stack);
                }
            }
        }

        damaged
    }

    fn interact(&self, player: &Arc<Player>, _item_stack: &mut ItemStack) -> bool {
        let can_add_passenger = self.ticks_underwater.load() < 60.0
            && !player.get_entity().has_vehicle()
            && self
                .vehicle
                .entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
                < self.max_passengers();

        if self.inventory.is_some() && (!can_add_passenger || player.get_entity().is_sneaking()) {
            let _ = self.open_custom_inventory_screen(player);
            return true;
        }

        if player.get_entity().is_sneaking() || !can_add_passenger {
            return false;
        }

        let world = self.vehicle.entity.world.load();
        let Some(vehicle) = world.get_entity_by_id(self.vehicle.entity.entity_id) else {
            return false;
        };

        let Some(passenger) = world.get_player_by_id(player.entity_id()) else {
            return false;
        };

        // TODO: vanilla `Entity.startRiding` also sets the rider's pose to standing and emits
        // `ENTITY_MOUNT`, like the minecart `start_riding`; a picked-up mob drops its leash.
        self.vehicle
            .entity
            .add_passenger(vehicle, passenger as Arc<dyn EntityBase>);

        true
    }

    fn set_paddle_state(&self, left: bool, right: bool) {
        self.set_paddles(left, right);
    }
    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }

    /// Vanilla `AbstractBoat.push`: an entity at or below the boat's bottom pushes it, another
    /// boat when its bottom is below this boat's top.
    fn push(&self, other: &dyn EntityBase) {
        let own_box = self.vehicle.entity.bounding_box.load();
        let other_box = other.get_entity().bounding_box.load();
        let other_is_boat = other
            .get_entity()
            .entity_type
            .has_tag(&tag::EntityType::MINECRAFT_BOAT);
        let allowed = if other_is_boat {
            other_box.min.y < own_box.max.y
        } else {
            other_box.min.y <= own_box.min.y
        };
        if allowed {
            default_push(self, other);
        }
    }

    fn is_pushable(&self) -> bool {
        true
    }
}
