use pumpkin_data::{
    Block, BlockDirection, BlockId, BlockState, block_properties::ShelfMushroomLikeProperties,
};
use pumpkin_util::{
    math::position::BlockPos,
    random::{RandomGenerator, RandomImpl},
};

use crate::generation::proto_chunk::GenerationCache;

const MIN_HEIGHT_OFFSET: i32 = 1;
const MAX_HEIGHT_OFFSET: i32 = 4;
const PER_SIDE_PLACEMENT_CHANCE: f32 = 0.25;
const MAX_AGE_EXCLUSIVE: i32 = 2;

pub struct ShelfMushroomTreeDecorator {
    pub probability: f32,
}

impl ShelfMushroomTreeDecorator {
    pub fn generate<T: GenerationCache>(
        &self,
        chunk: &mut T,
        random: &mut RandomGenerator,
        log_positions: &[BlockPos],
        decorations: &mut Vec<BlockPos>,
    ) {
        if random.next_f32() >= self.probability {
            return;
        }
        let (Some(first), Some(last)) = (log_positions.first(), log_positions.last()) else {
            return;
        };
        if first.0.y == last.0.y {
            let sides = if first.0.x == last.0.x {
                [BlockDirection::East, BlockDirection::West]
            } else {
                [BlockDirection::North, BlockDirection::South]
            };
            Self::place_on_fallen_log(chunk, random, log_positions, sides, decorations);
        } else {
            Self::place_on_standing_tree(chunk, random, log_positions, first.0.y, decorations);
        }
    }

    fn place_on_standing_tree<T: GenerationCache>(
        chunk: &mut T,
        random: &mut RandomGenerator,
        log_positions: &[BlockPos],
        tree_base_y: i32,
        decorations: &mut Vec<BlockPos>,
    ) {
        let first =
            BlockDirection::from_cardinal_direction(BlockDirection::random_horizontal(random));
        let sides = [first, first.rotate_clockwise()];
        for log_pos in log_positions {
            let height = log_pos.0.y - tree_base_y;
            if !(MIN_HEIGHT_OFFSET..=MAX_HEIGHT_OFFSET).contains(&height) {
                continue;
            }
            for facing in sides {
                if random.next_f32() > PER_SIDE_PLACEMENT_CHANCE {
                    continue;
                }
                let pos = log_pos.offset(facing.to_offset());
                if Self::can_replace(chunk, pos)
                    && !Self::is_block(chunk, pos.down(), BlockId::SHELF_MUSHROOM)
                {
                    Self::place(chunk, random, pos, facing, decorations);
                    break;
                }
            }
        }
    }

    fn place_on_fallen_log<T: GenerationCache>(
        chunk: &mut T,
        random: &mut RandomGenerator,
        log_positions: &[BlockPos],
        sides: [BlockDirection; 2],
        decorations: &mut Vec<BlockPos>,
    ) {
        for &log_pos in log_positions {
            for facing in sides {
                if random.next_f32() > PER_SIDE_PLACEMENT_CHANCE {
                    continue;
                }
                let pos = log_pos.offset(facing.to_offset());
                if Self::can_replace(chunk, pos)
                    && !Self::is_beside(chunk, pos, BlockId::SHELF_MUSHROOM)
                    && !Self::is_beside(chunk, log_pos, BlockId::SHELF_MUSHROOM)
                {
                    Self::place(chunk, random, pos, facing, decorations);
                }
            }
        }
    }

    fn place<T: GenerationCache>(
        chunk: &mut T,
        random: &mut RandomGenerator,
        pos: BlockPos,
        facing: BlockDirection,
        decorations: &mut Vec<BlockPos>,
    ) {
        let Some(facing) = facing.to_horizontal_facing() else {
            return;
        };
        let mut props = ShelfMushroomLikeProperties::default(&Block::SHELF_MUSHROOM);
        props.age = random.next_bounded_i32(MAX_AGE_EXCLUSIVE) as u8;
        props.facing = facing;
        let state_id = props.to_state_id(&Block::SHELF_MUSHROOM);
        chunk.set_block_state(&pos.0, BlockState::from_id(state_id));
        decorations.push(pos);
    }

    fn can_replace<T: GenerationCache>(chunk: &T, pos: BlockPos) -> bool {
        GenerationCache::get_block_state(chunk, &pos.0)
            .to_state()
            .replaceable()
            && !Self::is_block(chunk, pos, BlockId::WATER)
            && !Self::is_beside(chunk, pos, BlockId::WATER)
    }

    fn is_beside<T: GenerationCache>(chunk: &T, pos: BlockPos, block: BlockId) -> bool {
        BlockDirection::horizontal()
            .map(BlockDirection::from_cardinal_direction)
            .into_iter()
            .any(|direction| Self::is_block(chunk, pos.offset(direction.to_offset()), block))
    }

    fn is_block<T: GenerationCache>(chunk: &T, pos: BlockPos, block: BlockId) -> bool {
        GenerationCache::get_block_state(chunk, &pos.0).to_block_id() == block
    }
}
