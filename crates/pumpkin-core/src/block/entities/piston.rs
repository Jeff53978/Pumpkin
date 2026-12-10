use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crossbeam::atomic::AtomicCell;
use pumpkin_data::block_properties::{PistonHeadLikeProperties, PistonType};
use pumpkin_data::entity::EntityType;
use pumpkin_data::{Block, BlockDirection, BlockState};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_util::math::{boundingbox::BoundingBox, position::BlockPos, vector3::Vector3};
use pumpkin_world::block::BlockStateCodec;

use crate::block::blocks::piston::piston::PistonProps;
use crate::entity::EntityBase;
use crate::world::{BlockFlags, World};

use super::BlockEntity;

pub struct PistonBlockEntity {
    pub position: BlockPos,
    pub pushed_block_state: &'static BlockState,
    pub facing: BlockDirection,
    pub current_progress: AtomicCell<f32>,
    pub last_progress: AtomicCell<f32>,
    pub extending: bool,
    pub source: bool,
    /// Vanilla `lastTicked`: the game time of the last tick.
    pub last_ticked: AtomicCell<i64>,
}

impl PistonBlockEntity {
    pub const ID: &'static str = "minecraft:piston";

    const fn movement_direction(&self) -> BlockDirection {
        if self.extending {
            self.facing
        } else {
            self.facing.opposite()
        }
    }

    /// Vanilla's `getAmountExtended`: how far back from the block's final position
    /// the visual is at a given animation progress. Negative for extending.
    fn amount_extended(&self, progress: f32) -> f32 {
        if self.extending {
            progress - 1.0
        } else {
            1.0 - progress
        }
    }

    /// The moved block once the move is done, when vanilla's `getCollisionShape` puts its shape
    /// at the final position; `None` while it is still moving.
    #[must_use]
    pub fn finished_block_state(&self) -> Option<&'static BlockState> {
        (self.current_progress.load() >= 1.0).then_some(self.pushed_block_state)
    }

    /// Vanilla `getCollisionShape` as other entities collide with it: the moved block's shape
    /// at its current place along the move. A retracting piston keeps its extended base shape.
    #[must_use]
    pub fn collision_shapes(&self) -> Vec<BoundingBox> {
        let pos = self.position;
        let mut shapes = Vec::new();
        let moved_block = Block::from_state_id(self.pushed_block_state.id);
        let retracting_source = !self.extending && self.source;
        if retracting_source
            && (moved_block == &Block::PISTON || moved_block == &Block::STICKY_PISTON)
        {
            let mut props = PistonProps::from_state_id(self.pushed_block_state.id);
            props.extended = true;
            shapes.extend(
                BlockState::from_id(props.to_state_id(moved_block))
                    .get_block_collision_shapes_at(&pos)
                    .map(|shape| shape.at_pos(pos)),
            );
        }
        if self.current_progress.load() < 1.0
            && NOCLIP.with(Cell::get) == Some(self.movement_direction())
        {
            return shapes;
        }
        let offset = Self::dir_vec(
            self.facing,
            f64::from(self.amount_extended(self.current_progress.load())),
        );
        if retracting_source {
            shapes.push(
                Self::head_shape_aabb(BoundingBox::from_block(&pos), self.facing).shift(offset),
            );
        } else {
            shapes.extend(
                self.pushed_block_state
                    .get_block_collision_shapes_at(&pos)
                    .map(|shape| shape.at_pos(pos).shift(offset)),
            );
        }
        shapes
    }

    fn dir_vec(dir: BlockDirection, scale: f64) -> Vector3<f64> {
        let off = dir.to_offset();
        Vector3::new(
            f64::from(off.x) * scale,
            f64::from(off.y) * scale,
            f64::from(off.z) * scale,
        )
    }

    /// Vanilla `getCollisionRelatedBlockState`: a retracting piston base pushes with its
    /// head's shape, everything else with the moved block's own collision shape.
    fn collision_related_state(&self) -> &'static BlockState {
        let moved_block = Block::from_state_id(self.pushed_block_state.id);
        if !self.extending
            && self.source
            && (moved_block == &Block::PISTON || moved_block == &Block::STICKY_PISTON)
        {
            let mut head = PistonHeadLikeProperties::default(&Block::PISTON_HEAD);
            head.short = self.last_progress.load() > 0.25;
            head.r#type = if moved_block == &Block::STICKY_PISTON {
                PistonType::Sticky
            } else {
                PistonType::Normal
            };
            head.facing = PistonProps::from_state_id(self.pushed_block_state.id).facing;
            return BlockState::from_id(head.to_state_id(&Block::PISTON_HEAD));
        }
        self.pushed_block_state
    }

    /// Vanilla `PistonMath.getMovementArea`: the slab the leading face sweeps this tick.
    fn movement_area(aabb: BoundingBox, dir: BlockDirection, delta: f64) -> BoundingBox {
        let (mut min, mut max) = (aabb.min, aabb.max);
        match dir {
            BlockDirection::West => (min.x, max.x) = (aabb.min.x - delta, aabb.min.x),
            BlockDirection::East => (min.x, max.x) = (aabb.max.x, aabb.max.x + delta),
            BlockDirection::Down => (min.y, max.y) = (aabb.min.y - delta, aabb.min.y),
            BlockDirection::Up => (min.y, max.y) = (aabb.max.y, aabb.max.y + delta),
            BlockDirection::North => (min.z, max.z) = (aabb.min.z - delta, aabb.min.z),
            BlockDirection::South => (min.z, max.z) = (aabb.max.z, aabb.max.z + delta),
        }
        BoundingBox::new(min, max)
    }

    /// Vanilla `PistonMovingBlockEntity.moveCollidedEntities`.
    fn push_entities(&self, world: &Arc<World>, new_progress: f32) {
        let last = self.last_progress.load();
        let delta = f64::from(new_progress - last);
        if delta <= 0.0 {
            return;
        }
        let pos = self.position;
        let offset = Self::dir_vec(self.facing, f64::from(self.amount_extended(last)));
        // Blocks without a collision shape, such as rails, push nothing.
        let shapes: Vec<BoundingBox> = self
            .collision_related_state()
            .get_block_collision_shapes_at(&pos)
            .map(|shape| shape.at_pos(pos).shift(offset))
            .collect();
        let Some(bounds) = shapes.iter().copied().reduce(|a, b| a.minmax(&b)) else {
            return;
        };

        let motion_dir = self.movement_direction();
        let query = Self::movement_area(bounds, motion_dir, delta).minmax(&bounds);
        let cause_bounce = Block::from_state_id(self.pushed_block_state.id) == &Block::SLIME_BLOCK;
        for entity in world.get_entities_at_box(&query) {
            let e = entity.get_entity();
            if PISTON_IGNORED_ENTITIES.contains(&e.entity_type) {
                continue;
            }
            // Player movement is client-authoritative; vanilla still nudges them
            // via Entity.move(PISTON), but we skip them here to avoid teleport jank.
            if entity.get_player().is_some() {
                continue;
            }

            if cause_bounce {
                let mut velocity = e.velocity.load();
                match motion_dir {
                    BlockDirection::East => velocity.x = 1.0,
                    BlockDirection::West => velocity.x = -1.0,
                    BlockDirection::Up => velocity.y = 1.0,
                    BlockDirection::Down => velocity.y = -1.0,
                    BlockDirection::South => velocity.z = 1.0,
                    BlockDirection::North => velocity.z = -1.0,
                }
                e.velocity.store(velocity);
                e.velocity_dirty.store(true, Ordering::Relaxed);
            }

            let mut push = 0.0f64;
            for shape in &shapes {
                let area = Self::movement_area(*shape, motion_dir, delta);
                let entity_aabb = e.bounding_box.load();
                if area.intersects(&entity_aabb) {
                    push = push.max(Self::intersection_size(area, motion_dir, entity_aabb));
                    if push >= delta {
                        break;
                    }
                }
            }
            if push <= 0.0 {
                continue;
            }
            Self::move_entity_by_piston(
                motion_dir,
                entity.as_ref(),
                motion_dir,
                push.min(delta) + 0.01,
            );
            if !self.extending && self.source {
                Self::push_out_of_piston_body(entity.as_ref(), &pos, motion_dir, delta);
            }
        }
    }

    /// Vanilla `PistonMovingBlockEntity.moveStuckEntities`: a moving honey block drags the
    /// entities standing on it sideways.
    fn move_stuck_entities(&self, world: &Arc<World>, new_progress: f32) {
        const STICKY_HEIGHT: f64 = 1.500_001;
        if self.pushed_block_state.id != Block::HONEY_BLOCK.default_state.id {
            return;
        }
        let motion_dir = self.movement_direction();
        if matches!(motion_dir, BlockDirection::Up | BlockDirection::Down) {
            return;
        }
        let pos = self.position;
        let sticky_top = self
            .pushed_block_state
            .get_block_collision_shapes()
            .map(|shape| shape.max.y)
            .fold(0.0, f64::max);
        let offset = Self::dir_vec(
            motion_dir,
            f64::from(self.amount_extended(self.last_progress.load())),
        );
        let area = BoundingBox::new(
            Vector3::new(0.0, sticky_top, 0.0),
            Vector3::new(1.0, STICKY_HEIGHT, 1.0),
        )
        .at_pos(pos)
        .shift(offset);
        let delta = f64::from(new_progress - self.last_progress.load());
        for entity in world.get_all_at_box(&area) {
            let e = entity.get_entity();
            if PISTON_IGNORED_ENTITIES.contains(&e.entity_type)
                || entity.get_player().is_some()
                || !e.on_ground.load(Ordering::Relaxed)
            {
                continue;
            }
            let entity_pos = e.pos.load();
            if e.get_supporting_block_pos() == Some(pos)
                || (entity_pos.x >= area.min.x
                    && entity_pos.x <= area.max.x
                    && entity_pos.z >= area.min.z
                    && entity_pos.z <= area.max.z)
            {
                Self::move_entity_by_piston(motion_dir, entity.as_ref(), motion_dir, delta);
            }
        }
    }

    /// Vanilla `getIntersectionSize`: how much `entity` overlaps `swept` along
    /// `motion_dir`. Positive means the entity is in the path of the moving block.
    fn intersection_size(
        swept: BoundingBox,
        motion_dir: BlockDirection,
        entity: BoundingBox,
    ) -> f64 {
        match motion_dir {
            BlockDirection::East => swept.max.x - entity.min.x,
            BlockDirection::West => entity.max.x - swept.min.x,
            BlockDirection::Up => swept.max.y - entity.min.y,
            BlockDirection::Down => entity.max.y - swept.min.y,
            BlockDirection::South => swept.max.z - entity.min.z,
            BlockDirection::North => entity.max.z - swept.min.z,
        }
    }

    /// Vanilla `moveEntityByPiston`.
    fn move_entity_by_piston(
        piston_direction: BlockDirection,
        entity: &dyn EntityBase,
        dir: BlockDirection,
        distance: f64,
    ) {
        NOCLIP.with(|noclip| noclip.set(Some(piston_direction)));
        entity
            .get_entity()
            .move_by_piston(entity, Self::dir_vec(dir, distance));
        NOCLIP.with(|noclip| noclip.set(None));
    }

    /// Vanilla `push`: when a piston head retracts, shove entities that ended up
    /// inside the piston-body cube back out the opposite direction (slightly past
    /// the move they just got, so the net motion is essentially zero).
    fn push_out_of_piston_body(
        caller: &dyn EntityBase,
        piston_pos: &BlockPos,
        motion_dir: BlockDirection,
        amount: f64,
    ) {
        let entity = caller.get_entity();
        let body_aabb = BoundingBox::from_block(piston_pos);
        let entity_aabb = entity.bounding_box.load();
        if !body_aabb.intersects(&entity_aabb) {
            return;
        }
        let back = motion_dir.opposite();
        let e = Self::intersection_size(body_aabb, back, entity_aabb) + 0.01;
        let f = Self::intersection_size(
            body_aabb,
            back,
            Self::aabb_intersection(body_aabb, entity_aabb),
        ) + 0.01;
        if (e - f).abs() < 0.01 {
            let distance = e.min(amount) + 0.01;
            Self::move_entity_by_piston(motion_dir, caller, back, distance);
        }
    }

    /// Approximation of vanilla `PistonHeadBlock` collision shape: a 4-pixel
    /// (0.25 block) slab at the front face of the block in the facing direction.
    fn head_shape_aabb(block_aabb: BoundingBox, facing: BlockDirection) -> BoundingBox {
        const HEAD_THICKNESS: f64 = 0.25;
        let mut min = block_aabb.min;
        let mut max = block_aabb.max;
        match facing {
            BlockDirection::East => min.x = max.x - HEAD_THICKNESS,
            BlockDirection::West => max.x = min.x + HEAD_THICKNESS,
            BlockDirection::Up => min.y = max.y - HEAD_THICKNESS,
            BlockDirection::Down => max.y = min.y + HEAD_THICKNESS,
            BlockDirection::South => min.z = max.z - HEAD_THICKNESS,
            BlockDirection::North => max.z = min.z + HEAD_THICKNESS,
        }
        BoundingBox::new(min, max)
    }

    const fn aabb_intersection(a: BoundingBox, b: BoundingBox) -> BoundingBox {
        BoundingBox::new(
            Vector3::new(
                a.min.x.max(b.min.x),
                a.min.y.max(b.min.y),
                a.min.z.max(b.min.z),
            ),
            Vector3::new(
                a.max.x.min(b.max.x),
                a.max.y.min(b.max.y),
                a.max.z.min(b.max.z),
            ),
        )
    }

    pub fn finish(&self, world: &Arc<World>) {
        if self.last_progress.load() < 1.0 {
            let pos = self.position;
            world.remove_block_entity(&pos);
            if world.get_block(&pos) == &Block::MOVING_PISTON {
                let state = if self.source {
                    Block::AIR.default_state.id
                } else {
                    world.update_from_neighbor_shapes(self.pushed_block_state.id, &pos)
                };
                world.set_block_state(&pos, state, BlockFlags::NOTIFY_ALL);
                world.update_neighbor(&pos, Block::from_state_id(state));
            }
        }
    }
}

thread_local! {
    /// Vanilla `PistonMovingBlockEntity.NOCLIP`: while a piston moves an entity, moving blocks
    /// travelling the same way do not collide with it.
    static NOCLIP: Cell<Option<BlockDirection>> = const { Cell::new(None) };
}

/// Entities whose vanilla `getPistonPushReaction` is `IGNORE`.
const PISTON_IGNORED_ENTITIES: [&EntityType; 7] = [
    &EntityType::AREA_EFFECT_CLOUD,
    &EntityType::BLOCK_DISPLAY,
    &EntityType::ITEM_DISPLAY,
    &EntityType::TEXT_DISPLAY,
    &EntityType::INTERACTION,
    &EntityType::MARKER,
    &EntityType::OMINOUS_ITEM_SPAWNER,
];

const FACING: &str = "facing";
const LAST_PROGRESS: &str = "progress";
const EXTENDING: &str = "extending";
const SOURCE: &str = "source";

impl BlockEntity for PistonBlockEntity {
    fn resource_location(&self) -> &'static str {
        Self::ID
    }

    fn get_position(&self) -> BlockPos {
        self.position
    }

    fn tick(&self, world: &Arc<World>) {
        self.last_ticked.store(world.get_world_age());
        let current_progress = self.current_progress.load();
        self.last_progress.store(current_progress);
        if current_progress >= 1.0 {
            let pos = self.position;
            world.remove_block_entity(&pos);
            if world.get_block(&pos) == &Block::MOVING_PISTON {
                let moved = self.pushed_block_state;
                // Moving blocks that are already at the end of their travel count as their block.
                let finished_neighbors = BlockDirection::all()
                    .into_iter()
                    .filter_map(|direction| {
                        let neighbor = pos.offset(direction.to_offset());
                        let block_entity = world.get_block_entity(&neighbor)?;
                        let piston = block_entity.as_any().downcast_ref::<Self>()?;
                        (piston.current_progress.load() >= 1.0)
                            .then_some((neighbor, piston.pushed_block_state.id))
                    })
                    .collect();
                let mut new_state = world.with_moved_block_support(finished_neighbors, || {
                    world.update_from_neighbor_shapes(moved.id, &pos)
                });
                if new_state.to_state().is_air() {
                    // Vanilla places the moved block and then `updateOrDestroy` breaks it,
                    // dropping it, because it can't stay where it ended up.
                    world.set_block_state(
                        &pos,
                        moved.id,
                        // Vanilla flags 340.
                        BlockFlags::FORCE_STATE
                            | BlockFlags::MOVED
                            | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
                            | BlockFlags::UPDATE_KNOWN_SHAPE,
                    );
                    world.break_block(&pos, None, BlockFlags::NOTIFY_ALL);
                } else {
                    // Moved blocks lose their water, like vanilla.
                    if let Some(dry) = new_state.to_state().set_waterlogged(false) {
                        new_state = dry.id;
                    }
                    world.set_block_state(
                        &pos,
                        new_state,
                        BlockFlags::NOTIFY_ALL | BlockFlags::MOVED,
                    );
                    world.update_neighbor(&pos, Block::from_state_id(new_state));
                }
            }
            return;
        }
        let new_progress = (current_progress + 0.5).min(1.0);
        self.push_entities(world, new_progress);
        self.move_stuck_entities(world, new_progress);
        self.current_progress.store(new_progress);
    }

    fn from_nbt(nbt: &pumpkin_nbt::compound::NbtCompound, position: BlockPos) -> Self
    where
        Self: Sized,
    {
        let facing = nbt.get_byte(FACING).unwrap_or(0);
        let last_progress = nbt.get_float(LAST_PROGRESS).unwrap_or(0.0);
        let extending = nbt.get_bool(EXTENDING).unwrap_or(false);
        let source = nbt.get_bool(SOURCE).unwrap_or(false);
        let pushed_block_state = nbt
            .get_compound("blockState")
            .and_then(BlockStateCodec::state_from_nbt)
            .map_or(Block::AIR.default_state, BlockState::from_id);
        Self {
            pushed_block_state,
            position,
            facing: BlockDirection::from_index(facing as u8).unwrap_or(BlockDirection::Down),
            current_progress: last_progress.into(),
            last_progress: last_progress.into(),
            extending,
            source,
            last_ticked: AtomicCell::new(0),
        }
    }

    fn write_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_compound(
            "blockState",
            BlockStateCodec::state_to_nbt(self.pushed_block_state.id),
        );
        nbt.put_byte(FACING, self.facing.to_index() as i8);
        nbt.put_float(LAST_PROGRESS, self.last_progress.load());
        nbt.put_bool(EXTENDING, self.extending);
        nbt.put_bool(SOURCE, self.source);
    }

    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        let mut nbt = NbtCompound::new();
        nbt.put_compound(
            "blockState",
            BlockStateCodec::state_to_nbt(self.pushed_block_state.id),
        );
        nbt.put_byte(FACING, self.facing.to_index() as i8);
        nbt.put_float(LAST_PROGRESS, self.last_progress.load());
        nbt.put_bool(EXTENDING, self.extending);
        nbt.put_bool(SOURCE, self.source);
        // TODO: duplicated code because of async :c
        Some(nbt)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
