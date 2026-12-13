use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use std::sync::{Arc, Weak};

use crossbeam::atomic::AtomicCell;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::sound::Sound;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::tracked_data;
use pumpkin_data::world::WorldEvent;
use pumpkin_data::{Block, BlockDirection};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::CEntityPositionSync;
use pumpkin_util::Difficulty;
use pumpkin_util::math::approach;
use pumpkin_util::math::boundingbox::{BoundingBox, EntityDimensions};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use rand::RngExt;

use crate::entity::ai::behavior::hunting::{self, Hunt};
use crate::entity::ai::control::{Control, LookControlTrait};
use crate::entity::ai::goal::look_around::RandomLookAroundGoal;
use crate::entity::ai::goal::look_at_entity::LookAtEntityGoal;
use crate::entity::ai::goal::revenge::RevengeGoal;
use crate::entity::ai::goal::{Controls, Goal, to_goal_ticks};
use crate::entity::ai::target_match::TargetMatch;
use crate::entity::attributes::{Modifier, ModifierOperation};
use crate::entity::custom_sound::CustomSound;
use crate::entity::living::LivingEntity;
use crate::entity::mob::{Mob, MobEntity};
use crate::entity::projectile::shulker_bullet::ShulkerBulletEntity;
use crate::entity::spawn_util::is_face_full;
use crate::entity::{Entity, EntityBase};
use crate::world::World;
use crate::world::game_event::GameEventContext;

const DEFAULT_ATTACH_FACE: BlockDirection = BlockDirection::Down;
const NO_COLOR: u8 = 16;
const PEEK_PER_TICK: f32 = 0.05;
const MAX_TELEPORT_DISTANCE: i32 = 8;
const TELEPORT_ATTEMPTS: i32 = 5;
const OTHER_SHULKER_SCAN_RADIUS: f64 = 8.0;
const OTHER_SHULKER_LIMIT: f32 = 5.0;
const COVERED_ARMOR_MODIFIER_ID: &str = "minecraft:covered";
const COVERED_ARMOR: f64 = 20.0;
const ATTACK_RANGE_SQUARED: f64 = 400.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X = 0,
    Y = 1,
    Z = 2,
}

trait BlockDirectionExt {
    fn axis_of(self) -> Axis;
}

impl BlockDirectionExt for BlockDirection {
    fn axis_of(self) -> Axis {
        match self {
            Self::East | Self::West => Axis::X,
            Self::Up | Self::Down => Axis::Y,
            Self::North | Self::South => Axis::Z,
        }
    }
}

const SHULKER_HUNTS: &[Hunt] = &[
    Hunt::new(2, TargetMatch::Type(&EntityType::PLAYER), true),
    Hunt::new(3, TargetMatch::Enemy, true).matching(is_defense_target),
];

/// Vanilla `ShulkerDefenseAttackGoal`: only shulkers on a team defend themselves, within a search
/// area flattened along the attach axis.
fn is_defense_target(hunter: &dyn Mob, target: &LivingEntity, _world: &World) -> bool {
    const FLATTENED_RANGE: f64 = 4.0;
    let Some(shulker) = hunter.cast_any().downcast_ref::<ShulkerEntity>() else {
        return false;
    };
    let living = &shulker.mob_entity.living_entity;
    let range = living.get_attribute_value(&Attributes::FOLLOW_RANGE);
    let bounds = living.entity.bounding_box.load();
    let area = match shulker.get_attach_face().axis_of() {
        Axis::X => bounds.expand(FLATTENED_RANGE, range, range),
        Axis::Y => bounds.expand(range, FLATTENED_RANGE, range),
        Axis::Z => bounds.expand(range, range, FLATTENED_RANGE),
    };
    area.intersects(&target.entity.bounding_box.load()) && shulker.get_team().is_some()
}

/// Vanilla `getPhysicalPeek`.
fn physical_peek(amount: f32) -> f32 {
    0.5 - ((0.5 + amount) * std::f32::consts::PI).sin() * 0.5
}

/// Vanilla `getProgressAabb`.
fn progress_aabb(
    size: f32,
    direction: BlockDirection,
    progress_to: f32,
    position: Vector3<f64>,
) -> BoundingBox {
    progress_delta_aabb(size, direction, -1.0, progress_to, position)
}

/// Vanilla `getProgressDeltaAabb`.
fn progress_delta_aabb(
    size: f32,
    direction: BlockDirection,
    progress_from: f32,
    progress_to: f32,
    position: Vector3<f64>,
) -> BoundingBox {
    let size = f64::from(size);
    let half = size * 0.5;
    let step = direction.to_offset().to_f64();
    let farthest = f64::from(progress_from.max(progress_to)) * size;
    let nearest = (1.0 + f64::from(progress_from.min(progress_to))) * size;
    let mut bounds = BoundingBox::new(
        Vector3::new(-half, 0.0, -half),
        Vector3::new(half, size, half),
    )
    .expand_towards(step.x * farthest, step.y * farthest, step.z * farthest);
    // Vanilla `AABB.contract` by the negated direction moves the side the lid came from.
    let contract = |min: &mut f64, max: &mut f64, step: f64| {
        if step > 0.0 {
            *min += nearest;
        } else if step < 0.0 {
            *max -= nearest;
        }
    };
    contract(&mut bounds.min.x, &mut bounds.max.x, step.x);
    contract(&mut bounds.min.y, &mut bounds.max.y, step.y);
    contract(&mut bounds.min.z, &mut bounds.max.z, step.z);
    BoundingBox::new(bounds.min + position, bounds.max + position)
}

fn is_peaceful(entity: &Entity) -> bool {
    entity.world.load().level_info.load().difficulty == Difficulty::Peaceful
}

pub struct ShulkerEntity {
    pub mob_entity: MobEntity,
    attach_face: AtomicU8,
    peek_amount: AtomicU8,
    color: AtomicU8,
    current_peek_amount: AtomicCell<f32>,
    prev_peek_amount: AtomicCell<f32>,
    /// Where the last tick left the shulker, to notice every kind of move.
    last_block_pos: AtomicCell<Option<BlockPos>>,
}

impl ShulkerEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let shulker = Self {
            mob_entity,
            attach_face: AtomicU8::new(DEFAULT_ATTACH_FACE as u8),
            peek_amount: AtomicU8::new(0),
            color: AtomicU8::new(NO_COLOR),
            current_peek_amount: AtomicCell::new(0.0),
            prev_peek_amount: AtomicCell::new(0.0),
            last_block_pos: AtomicCell::new(None),
        };
        let mob_arc = Arc::new(shulker);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        *mob_arc
            .mob_entity
            .look_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Box::new(ShulkerLookControl::default());

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;
            let target_selector = &mob_arc.mob_entity.target_selector;

            goal_selector.add_goal(
                1,
                LookAtEntityGoal::with_default(mob_weak, &EntityType::PLAYER, 8.0),
            );
            goal_selector.add_goal(
                4,
                Box::new(ShulkerAttackGoal::new(Arc::downgrade(&mob_arc))),
            );
            goal_selector.add_goal(7, Box::new(ShulkerPeekGoal::new(Arc::downgrade(&mob_arc))));
            goal_selector.add_goal(8, Box::new(RandomLookAroundGoal::default()));

            target_selector.add_goal(
                1,
                Box::new(
                    RevengeGoal::new(true)
                        .ignoring(|entity_type| entity_type == &EntityType::SHULKER)
                        .alerting_others(),
                ),
            );
            hunting::apply(target_selector, &mob_arc.mob_entity, SHULKER_HUNTS);
        };

        mob_arc
    }

    pub fn get_attach_face(&self) -> BlockDirection {
        BlockDirection::try_from(i32::from(self.attach_face.load(Ordering::Relaxed)))
            .unwrap_or(DEFAULT_ATTACH_FACE)
    }

    pub fn set_attach_face(&self, face: BlockDirection) {
        self.attach_face.store(face as u8, Ordering::Relaxed);
        self.mob_entity
            .living_entity
            .entity
            .set_synced_data(tracked_data::shulker::ATTACH_FACE_ID, VarInt(face as i32));
        self.update_bounding_box();
    }

    /// Vanilla `makeBoundingBox`: the shell plus the opened lid.
    fn update_bounding_box(&self) {
        let entity = &self.mob_entity.living_entity.entity;
        entity.bounding_box.store(progress_aabb(
            entity.scale.load(),
            self.get_attach_face().opposite(),
            physical_peek(self.current_peek_amount.load()),
            entity.pos.load(),
        ));
    }

    pub fn get_color(&self) -> Option<u8> {
        let c = self.color.load(Ordering::Relaxed);
        if c == NO_COLOR { None } else { Some(c) }
    }

    pub fn set_color(&self, color: Option<u8>) {
        let val = color.unwrap_or(NO_COLOR);
        self.color.store(val, Ordering::Relaxed);
        let entity = &self.mob_entity.living_entity.entity;
        entity.set_synced_data(tracked_data::shulker::COLOR, val as i8);
    }

    pub fn get_raw_peek(&self) -> u8 {
        self.peek_amount.load(Ordering::Relaxed)
    }

    /// Vanilla `setRawPeekAmount`.
    pub fn set_raw_peek(&self, amount: u8) {
        let living = &self.mob_entity.living_entity;
        living.update_attribute(&Attributes::ARMOR, |armor| {
            armor.remove_modifier(COVERED_ARMOR_MODIFIER_ID);
            if amount == 0 {
                armor.add_or_replace_permanent_modifier(Modifier {
                    id: COVERED_ARMOR_MODIFIER_ID.to_string(),
                    amount: COVERED_ARMOR,
                    operation: ModifierOperation::Add,
                });
            }
        });
        let (sound, event) = if amount == 0 {
            (Sound::EntityShulkerClose, GameEvent::ContainerClose)
        } else {
            (Sound::EntityShulkerOpen, GameEvent::ContainerOpen)
        };
        self.play_entity_sound(sound, 1.0, 1.0);
        self.emit_event(event, living.entity.pos.load());
        self.store_raw_peek(amount);
    }

    /// Sets the synced peek without the sound, game event and armor that opening and closing has.
    fn store_raw_peek(&self, amount: u8) {
        self.peek_amount.store(amount, Ordering::Relaxed);
        self.mob_entity
            .living_entity
            .entity
            .set_synced_data(tracked_data::shulker::PEEK_ID, amount);
    }

    fn emit_event(&self, event: GameEvent, position: Vector3<f64>) {
        self.mob_entity
            .living_entity
            .entity
            .world
            .load()
            .emit_game_event_with_context(
                event.name(),
                position,
                &GameEventContext {
                    source_entity: Some(self),
                },
            );
    }

    pub fn is_closed(&self) -> bool {
        self.peek_amount.load(Ordering::Relaxed) == 0
    }

    fn update_peek_amount(&self) -> bool {
        let current = self.current_peek_amount.load();
        self.prev_peek_amount.store(current);
        let target = f32::from(self.get_raw_peek()) * 0.01;
        if current == target {
            return false;
        }
        self.current_peek_amount
            .store(approach(current, target, PEEK_PER_TICK));
        true
    }

    /// Vanilla `onPeekAmountChange`: resizes the shulker and lets the opening lid push entities.
    fn on_peek_amount_change(&self) {
        let entity = &self.mob_entity.living_entity.entity;
        let current = self.current_peek_amount.load();
        let attach_face = self.get_attach_face();

        let base = Entity::type_dimensions(entity.entity_type);
        let height_scale = if attach_face == BlockDirection::Down && current > 0.0 {
            1.0 + current
        } else {
            1.0
        };
        entity.set_default_dimensions(EntityDimensions {
            width: base.width,
            height: base.height * height_scale,
            eye_height: base.eye_height * height_scale,
        });
        self.snap_to_block();
        self.update_bounding_box();

        let peek = physical_peek(current);
        let old_peek = physical_peek(self.prev_peek_amount.load());
        let push = f64::from((peek - old_peek) * entity.scale.load());
        if push <= 0.0 {
            return;
        }
        let direction = attach_face.opposite();
        let movement = direction.to_offset().to_f64().multiply(push, push, push);
        let swept = progress_delta_aabb(
            entity.scale.load(),
            direction,
            old_peek,
            peek,
            entity.pos.load(),
        );
        for other in entity.world.load().get_all_at_box(&swept) {
            let other_entity = other.get_entity();
            if other_entity.entity_id == entity.entity_id
                || other_entity.entity_type == &EntityType::SHULKER
                || other.is_spectator()
                || entity.is_passenger_of_same_vehicle(other_entity)
                || other_entity.no_physics.load(Ordering::Relaxed)
            {
                continue;
            }
            other_entity.move_entity(other.as_ref(), movement);
        }
    }

    /// Vanilla `setPos`: a shulker always sits in the middle of its block.
    fn snap_to_block(&self) {
        let entity = &self.mob_entity.living_entity.entity;
        if entity.has_vehicle() {
            return;
        }
        let pos = entity.pos.load();
        let snapped = Vector3::new(
            pos.x.floor() + 0.5,
            (pos.y + 0.5).floor(),
            pos.z.floor() + 0.5,
        );
        if pos != snapped {
            entity.set_pos(snapped);
        }
    }

    fn find_attachable_face(&self, pos: &BlockPos) -> Option<BlockDirection> {
        BlockDirection::all()
            .into_iter()
            .find(|direction| self.can_stay_at(pos, *direction))
    }

    fn can_stay_at(&self, pos: &BlockPos, face: BlockDirection) -> bool {
        let entity = &self.mob_entity.living_entity.entity;
        let world = entity.world.load();

        let (block, state) = world.get_block_and_state(pos);
        let moving_piston_here = block == &Block::MOVING_PISTON && *pos == entity.block_pos.load();
        if !state.is_air() && !moving_piston_here {
            return false;
        }

        let opposite_face = face.opposite();
        if !world
            .get_block_state_if_loaded(&pos.offset_direction(face))
            .is_some_and(|state| is_face_full(state, opposite_face))
        {
            return false;
        }
        let fully_opened = progress_aabb(entity.scale.load(), opposite_face, 1.0, pos.to_f64())
            .contract_all(1.0e-6);
        world.no_collision(self, fully_opened)
    }

    fn find_new_attachment(&self) {
        let pos = self.mob_entity.living_entity.entity.block_pos.load();
        if let Some(face) = self.find_attachable_face(&pos) {
            self.set_attach_face(face);
        } else {
            self.teleport_somewhere();
        }
    }

    pub fn teleport_somewhere(&self) -> bool {
        let entity = &self.mob_entity.living_entity.entity;
        if self.mob_entity.is_no_ai() || !self.mob_entity.living_entity.is_alive() {
            return false;
        }
        let old_pos = entity.block_pos.load();
        let world = entity.world.load();

        for _ in 0..TELEPORT_ATTEMPTS {
            let offset =
                || rand::rng().random_range(-MAX_TELEPORT_DISTANCE..=MAX_TELEPORT_DISTANCE);
            let target = old_pos.add(offset(), offset(), offset());
            if target.0.y <= world.dimension.min_y
                || !world.get_block_state(&target).is_air()
                || !world
                    .worldborder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains_block(target.0.x, target.0.z)
                || !world.no_collision(self, BoundingBox::from_block(&target).contract_all(1.0e-6))
            {
                continue;
            }
            let Some(face) = self.find_attachable_face(&target) else {
                continue;
            };
            if world
                .get_block(&target.offset_direction(face))
                .has_tag(&tag::Block::MINECRAFT_SHULKER_DOES_NOT_TELEPORT_TO)
            {
                continue;
            }

            if let Some(vehicle) = entity.get_vehicle() {
                vehicle
                    .get_entity()
                    .remove_passenger_before_teleport(entity.entity_id);
            }
            self.set_attach_face(face);
            self.play_entity_sound(Sound::EntityShulkerTeleport, 1.0, 1.0);

            let new_pos = target.to_f64();
            entity.set_pos(new_pos);
            self.update_bounding_box();
            self.last_block_pos.store(Some(target));
            world.broadcast_to_chunk(
                entity.chunk_pos.load(),
                &CEntityPositionSync::new(
                    entity.entity_id.into(),
                    new_pos,
                    Vector3::new(0.0, 0.0, 0.0),
                    entity.yaw.load(),
                    entity.pitch.load(),
                    entity.head_yaw.load(),
                    entity.on_ground.load(Ordering::Relaxed),
                ),
            );
            entity.last_sent_pos.store(new_pos);

            self.emit_event(GameEvent::Teleport, old_pos.to_centered_f64());
            world.sync_world_event(
                WorldEvent::ParticlesShulkerTeleport,
                old_pos,
                old_pos.pack_difference_in_position(
                    &target,
                    MAX_TELEPORT_DISTANCE,
                    MAX_TELEPORT_DISTANCE,
                    MAX_TELEPORT_DISTANCE,
                ),
            );
            self.store_raw_peek(0);
            self.mob_entity.set_target(None);
            return true;
        }
        false
    }

    /// Vanilla `hitByShulkerBullet`: an open shulker that teleports away may leave a copy behind.
    fn hit_by_shulker_bullet(&self) {
        let entity = &self.mob_entity.living_entity.entity;
        let old_position = entity.pos.load();
        let scan_area = entity
            .bounding_box
            .load()
            .expand_all(OTHER_SHULKER_SCAN_RADIUS);
        if self.is_closed() || !self.teleport_somewhere() {
            return;
        }
        let world = entity.world.load_full();
        let shulkers = world
            .get_entities_of_type_at_box(&scan_area, |entity_type| {
                entity_type == &EntityType::SHULKER
            })
            .iter()
            .filter(|shulker| shulker.get_entity().is_alive())
            .count();
        let failure_chance = (shulkers as f32 - 1.0) / OTHER_SHULKER_LIMIT;
        if rand::random::<f32>() < failure_chance {
            return;
        }
        let baby = Self::new(Entity::new(
            world.clone(),
            old_position,
            &EntityType::SHULKER,
        ));
        baby.set_color(self.get_color());
        world.spawn_entity(baby);
    }
}

impl Mob for ShulkerEntity {
    fn is_monster_class(&self) -> bool {
        false
    }

    fn as_custom_sound(&self) -> Option<&dyn CustomSound> {
        Some(self)
    }

    fn get_ambient_sound(&self) -> Option<Sound> {
        (!self.is_closed()).then_some(Sound::EntityShulkerAmbient)
    }

    fn mob_is_collidable(&self, _entity: Option<&dyn EntityBase>) -> bool {
        self.mob_entity.living_entity.entity.is_alive()
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_byte("AttachFace", self.attach_face.load(Ordering::Relaxed) as i8);
        nbt.put_byte("Peek", self.get_raw_peek() as i8);
        nbt.put_byte("Color", self.color.load(Ordering::Relaxed) as i8);
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        let face = nbt
            .get_byte("AttachFace")
            .and_then(|face| BlockDirection::try_from(i32::from(face)).ok())
            .unwrap_or(DEFAULT_ATTACH_FACE);
        self.set_attach_face(face);
        self.store_raw_peek(nbt.get_byte("Peek").unwrap_or(0) as u8);
        self.set_color(nbt.get_byte("Color").map(|color| color as u8));
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn get_mob_gravity(&self) -> f64 {
        0.0
    }

    fn mob_tick(&self, caller: &dyn EntityBase) {
        let entity = &self.mob_entity.living_entity.entity;

        if !entity.is_alive() {
            return;
        }

        entity.velocity.store(Vector3::new(0.0, 0.0, 0.0));
        self.snap_to_block();
        let block_pos = entity.block_pos.load();
        if self
            .last_block_pos
            .swap(Some(block_pos))
            .is_some_and(|last| last != block_pos)
        {
            self.store_raw_peek(0);
        }

        if entity.has_vehicle() {
            // Vanilla `startRiding`
            if self.get_attach_face() != BlockDirection::Down {
                self.set_attach_face(BlockDirection::Down);
            }
        } else if !self.can_stay_at(&block_pos, self.get_attach_face()) {
            self.find_new_attachment();
        }

        if self.update_peek_amount() {
            self.on_peek_amount_change();
        } else {
            self.update_bounding_box();
        }

        if self.get_attach_face() == BlockDirection::Down {
            let below = entity.block_pos.load().down();
            let world = entity.world.load_full();
            let (block, state) = world.get_block_and_state(&below);
            if block == &Block::BRITTLE_ICE {
                world
                    .block_registry
                    .on_entity_step(block, &world, caller, &below, state, false);
            }
        }
    }

    fn on_damage_with_context(
        &self,
        damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        let living = &self.mob_entity.living_entity;
        if living.health.load() < living.get_max_health() * 0.5
            && rand::rng().random_range(0..4) == 0
        {
            self.teleport_somewhere();
        } else if damage_type.has_tag(&tag::DamageType::MINECRAFT_IS_PROJECTILE)
            && source.is_some_and(|source| {
                source.get_entity().entity_type == &EntityType::SHULKER_BULLET
            })
        {
            self.hit_by_shulker_bullet();
        }
        true
    }

    /// Arrows bounce off a closed shell.
    fn pre_damage(&self, _damage_type: DamageType, source: Option<&dyn EntityBase>) -> bool {
        const ARROWS: &[&EntityType] = &[
            &EntityType::ARROW,
            &EntityType::SPECTRAL_ARROW,
            &EntityType::TRIDENT,
        ];
        !(self.is_closed()
            && source.is_some_and(|source| ARROWS.contains(&source.get_entity().entity_type)))
    }
}

impl CustomSound for ShulkerEntity {
    fn death_sound(&self) -> Option<Sound> {
        Some(Sound::EntityShulkerDeath)
    }

    fn hurt_sound(&self) -> Option<Sound> {
        Some(if self.is_closed() {
            Sound::EntityShulkerHurtClosed
        } else {
            Sound::EntityShulkerHurt
        })
    }
}

/// Vanilla `ShulkerLookControl`: the head turns around the attach axis and never tilts.
#[derive(Default)]
struct ShulkerLookControl {
    wanted: Vector3<f64>,
    max_yaw_change: f32,
    look_at_timer: i32,
}

impl Control for ShulkerLookControl {}

impl ShulkerLookControl {
    /// Vanilla `getYRotD`.
    fn target_yaw(&self, mob: &dyn Mob) -> Option<f32> {
        let shulker = mob.cast_any().downcast_ref::<ShulkerEntity>()?;
        let up = shulker.get_attach_face().opposite();
        // `Direction.getRotation` applied to south.
        let forward = match up {
            BlockDirection::Up => Vector3::new(0.0, 0.0, 1.0),
            BlockDirection::Down => Vector3::new(0.0, 0.0, -1.0),
            _ => Vector3::new(0.0, -1.0, 0.0),
        };
        let right = up.to_offset().to_f64().cross(&forward);
        let entity = mob.get_entity();
        let pos = entity.pos.load();
        let out = Vector3::new(
            self.wanted.x - pos.x,
            self.wanted.y - entity.get_eye_y(),
            self.wanted.z - pos.z,
        );
        let (delta_right, delta_forward) = (right.dot(&out), forward.dot(&out));
        (delta_right.abs() > 1.0e-5 || delta_forward.abs() > 1.0e-5)
            .then(|| (-delta_right).atan2(delta_forward).to_degrees() as f32)
    }
}

impl LookControlTrait for ShulkerLookControl {
    fn wanted_position(&self) -> Option<Vector3<f64>> {
        Some(self.wanted)
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let entity = mob.get_entity();
        entity.set_pitch(0.0);
        let head_yaw = entity.head_yaw.load();
        if self.look_at_timer > 0 {
            self.look_at_timer -= 1;
            if let Some(yaw) = self.target_yaw(mob) {
                entity
                    .head_yaw
                    .store(self.change_angle(head_yaw, yaw, self.max_yaw_change));
            }
        } else {
            entity
                .head_yaw
                .store(self.change_angle(head_yaw, entity.body_yaw.load(), 10.0));
        }
    }

    fn look_at_with_range(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        max_yaw_change: f32,
        _max_pitch_change: f32,
    ) {
        self.wanted = Vector3::new(x, y, z);
        self.max_yaw_change = max_yaw_change;
        self.look_at_timer = 2;
    }
}

struct ShulkerAttackGoal {
    shulker: Weak<ShulkerEntity>,
    attack_cooldown: AtomicI32,
}

impl ShulkerAttackGoal {
    const fn new(shulker: Weak<ShulkerEntity>) -> Self {
        Self {
            shulker,
            attack_cooldown: AtomicI32::new(20),
        }
    }
}

impl Goal for ShulkerAttackGoal {
    fn controls(&self) -> Controls {
        Controls::MOVE | Controls::LOOK
    }

    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        let mob_entity = mob.get_mob_entity();
        mob_entity.get_target().is_some_and(|target| {
            target
                .get_living_entity()
                .is_some_and(LivingEntity::is_alive)
        }) && !is_peaceful(&mob_entity.living_entity.entity)
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        self.can_start(mob)
    }

    fn start(&mut self, _mob: &dyn Mob) {
        self.attack_cooldown.store(20, Ordering::Relaxed);
        if let Some(shulker) = self.shulker.upgrade() {
            shulker.set_raw_peek(100);
        }
    }

    fn stop(&mut self, _mob: &dyn Mob) {
        if let Some(shulker) = self.shulker.upgrade() {
            shulker.set_raw_peek(0);
        }
    }

    fn should_run_every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &dyn Mob) {
        let Some(shulker) = self.shulker.upgrade() else {
            return;
        };
        let mob_entity = mob.get_mob_entity();
        let entity = &mob_entity.living_entity.entity;
        if is_peaceful(entity) {
            return;
        }
        let cooldown = self.attack_cooldown.fetch_sub(1, Ordering::Relaxed) - 1;
        let Some(target) = mob_entity.get_target() else {
            return;
        };
        mob_entity.look_at_entity(target.as_ref(), 180.0, 180.0);

        let target_entity = target.get_entity();
        let distance = entity
            .pos
            .load()
            .squared_distance_to_vec(&target_entity.pos.load());
        if distance >= ATTACK_RANGE_SQUARED {
            mob_entity.set_target(None);
            return;
        }
        if cooldown > 0 {
            return;
        }
        self.attack_cooldown.store(
            20 + mob.get_random().random_range(0..10) * 20 / 2,
            Ordering::Relaxed,
        );
        entity
            .world
            .load_full()
            .spawn_entity(Arc::new(ShulkerBulletEntity::new(
                entity,
                target_entity,
                shulker.get_attach_face().axis_of(),
            )));
        let pitch =
            (mob.get_random().random::<f32>() - mob.get_random().random::<f32>()) * 0.2 + 1.0;
        shulker.play_entity_sound(Sound::EntityShulkerShoot, 2.0, pitch);
    }
}

struct ShulkerPeekGoal {
    shulker: Weak<ShulkerEntity>,
    peek_time: AtomicI32,
}

impl ShulkerPeekGoal {
    const fn new(shulker: Weak<ShulkerEntity>) -> Self {
        Self {
            shulker,
            peek_time: AtomicI32::new(0),
        }
    }
}

impl Goal for ShulkerPeekGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        let Some(shulker) = self.shulker.upgrade() else {
            return false;
        };
        let has_target = mob.get_mob_entity().get_target().is_some();
        if has_target {
            return false;
        }
        if mob.get_random().random_range(0..to_goal_ticks(40)) != 0 {
            return false;
        }
        let pos = mob.get_mob_entity().living_entity.entity.block_pos.load();
        let face = shulker.get_attach_face();
        shulker.can_stay_at(&pos, face)
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        let has_target = mob.get_mob_entity().get_target().is_some();
        !has_target && self.peek_time.load(Ordering::Relaxed) > 0
    }

    fn start(&mut self, mob: &dyn Mob) {
        let duration = 20 * (1 + mob.get_random().random_range(0..3));
        self.peek_time
            .store(to_goal_ticks(duration), Ordering::Relaxed);
        if let Some(shulker) = self.shulker.upgrade() {
            shulker.set_raw_peek(30);
        }
    }

    fn stop(&mut self, _mob: &dyn Mob) {
        let Some(shulker) = self.shulker.upgrade() else {
            return;
        };
        let has_target = shulker.mob_entity.get_target().is_some();
        if !has_target {
            shulker.set_raw_peek(0);
        }
    }

    fn tick(&mut self, _mob: &dyn Mob) {
        self.peek_time.fetch_sub(1, Ordering::Relaxed);
    }
}

trait BlockPosExt {
    fn offset_direction(&self, dir: BlockDirection) -> Self;
}

impl BlockPosExt for BlockPos {
    fn offset_direction(&self, dir: BlockDirection) -> Self {
        let offset = dir.to_offset();
        Self::new(
            self.0.x + offset.x,
            self.0.y + offset.y,
            self.0.z + offset.z,
        )
    }
}
