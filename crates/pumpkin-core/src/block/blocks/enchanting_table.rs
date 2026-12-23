use std::sync::Arc;
use std::sync::Mutex;

use crate::block::entities::enchanting_table::EnchantingTableBlockEntity;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, GetScreenHandlerFactoryArgs, NormalUseArgs, PathComputationType, PlacedArgs,
};
use pumpkin_data::{
    BlockState,
    tag::{self, Taggable},
    translation,
};
use pumpkin_inventory::enchanting::enchanting_screen_handler::EnchantingTableScreenHandler;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandlerFactory, SharedScreenHandler,
};
use pumpkin_inventory::{Inventory, SimpleInventory};
use pumpkin_macros::pumpkin_block;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::text::TextComponent;

/// Shelves that count in vanilla `EnchantmentHelper.getEnchantmentCost`.
const MAX_BOOKSHELVES: usize = 15;

/// Vanilla `EnchantingTableBlock.BOOKSHELF_OFFSETS`: the ring two blocks out, two layers high.
fn bookshelf_offsets() -> impl Iterator<Item = (i32, i32, i32)> {
    (0..=1)
        .flat_map(|y| (-2..=2).flat_map(move |z| (-2..=2).map(move |x| (x, y, z))))
        .filter(|&(x, _, z)| i32::abs(x) == 2 || i32::abs(z) == 2)
}

#[pumpkin_block("minecraft:enchanting_table")]
pub struct EnchantingTableBlock;

impl BlockBehaviour for EnchantingTableBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        let entity = EnchantingTableBlockEntity::new(*args.position);
        args.world.add_block_entity(Arc::new(entity));
    }

    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(factory) = self.get_screen_handler_factory(GetScreenHandlerFactoryArgs {
            server: args.server,
            world: args.world,
            block: args.block,
            position: args.position,
            player: args.player,
        }) {
            args.player
                .open_handled_screen(factory.as_ref(), Some(*args.position));
        }
        BlockActionResult::Success
    }

    fn get_screen_handler_factory(
        &self,
        args: GetScreenHandlerFactoryArgs<'_>,
    ) -> Option<Box<dyn ScreenHandlerFactory>> {
        let seed = args.player.enchantment_seed();
        Some(Box::new(EnchantingTableScreenFactory {
            world: args.world.clone(),
            position: *args.position,
            seed,
        }))
    }

    fn is_pathfindable(&self, _state: &BlockState, _computation_type: PathComputationType) -> bool {
        false
    }
}

impl EnchantingTableBlock {
    fn count_bookshelves(world: &Arc<crate::world::World>, table: &BlockPos) -> i32 {
        bookshelf_offsets()
            .filter(|&offset| Self::is_valid_book_shelf(world, table, offset))
            .count()
            .min(MAX_BOOKSHELVES) as i32
    }

    /// Vanilla `EnchantingTableBlock.isValidBookShelf`: only the block halfway to the shelf has
    /// to be free.
    fn is_valid_book_shelf(
        world: &Arc<crate::world::World>,
        table: &BlockPos,
        (x, y, z): (i32, i32, i32),
    ) -> bool {
        world
            .get_block(&table.add(x, y, z))
            .has_tag(&tag::Block::MINECRAFT_ENCHANTMENT_POWER_PROVIDER)
            && world
                .get_block(&table.add(x / 2, y, z / 2))
                .has_tag(&tag::Block::MINECRAFT_ENCHANTMENT_POWER_TRANSMITTER)
    }
}

struct EnchantingTableScreenFactory {
    world: Arc<crate::world::World>,
    position: BlockPos,
    seed: i32,
}

impl ScreenHandlerFactory for EnchantingTableScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        _player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let inventory: Arc<dyn Inventory> = Arc::new(SimpleInventory::new(2));
        let world = self.world.clone();
        let position = self.position;
        let handler = EnchantingTableScreenHandler::new(
            sync_id,
            player_inventory,
            &inventory,
            self.seed,
            Box::new(move || EnchantingTableBlock::count_bookshelves(&world, &position)),
        );
        let screen_handler_arc = Arc::new(Mutex::new(handler));
        Some(screen_handler_arc as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        pumpkin_macros::translate_cross!(
            translation::java::CONTAINER_ENCHANT,
            translation::bedrock::CONTAINER_ENCHANT
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::Block;
    use pumpkin_util::math::vector2::Vector2;
    use pumpkin_world::{chunk::ChunkData, world::BlockFlags};

    /// Torches between the table and the shelves block only the shelves they are halfway to.
    #[tokio::test]
    async fn torches_block_only_the_shelves_behind_them() -> Result<(), Box<dyn std::error::Error>>
    {
        let folder = tempfile::tempdir()?;
        let server = crate::entity::ai::test_support::server(&folder).await?;
        let world = server
            .worlds
            .load()
            .first()
            .cloned()
            .ok_or("missing overworld")?;
        world
            .level
            .loaded_chunks
            .insert(Vector2::new(0, 0), ChunkData::empty_sync(0, 0));
        let table = BlockPos::new(8, 64, 8);
        let place = |(x, y, z): (i32, i32, i32), block: &'static Block| {
            world.set_block_state(
                &table.add(x, y, z),
                block.default_state.id,
                BlockFlags::empty(),
            );
        };
        for y in 0..=1 {
            for offset in -1..=1 {
                place((-2, y, offset), &Block::BOOKSHELF);
                place((2, y, offset), &Block::BOOKSHELF);
                place((offset, y, 2), &Block::BOOKSHELF);
            }
        }
        for (x, y, z) in [(-2, 1, -1), (2, 1, -1)] {
            place((x, y, z), &Block::AIR);
        }
        assert_eq!(EnchantingTableBlock::count_bookshelves(&world, &table), 15);

        for x in [-1, 1] {
            place((x, 1, 1), &Block::WALL_TORCH);
        }
        assert_eq!(EnchantingTableBlock::count_bookshelves(&world, &table), 15);

        place((0, 1, 1), &Block::WALL_TORCH);
        assert_eq!(EnchantingTableBlock::count_bookshelves(&world, &table), 13);

        server.shutdown().await;
        Ok(())
    }
}
