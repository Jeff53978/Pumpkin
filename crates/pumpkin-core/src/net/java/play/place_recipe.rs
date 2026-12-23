#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    pub fn handle_place_recipe(
        &self,
        server: &Arc<Server>,
        player: &Arc<Player>,
        packet: &SPlaceRecipe,
    ) {
        use crate::net::java::recipe_helper::{PlacementInfo, RecipePlacer};
        use pumpkin_data::recipes::CookingRecipeType;
        use pumpkin_data::screen::WindowType;
        use pumpkin_inventory::crafting::crafting_inventory::CraftingInventory;
        use pumpkin_inventory::crafting::crafting_screen_handler::crafting_recipe_matches;
        use pumpkin_inventory::crafting::recipe_provider::{GenericRecipe, RecipeProvider};
        use pumpkin_inventory::crafting::recipes::RecipeInputInventory;
        use pumpkin_protocol::codec::recipe::{DisplayedRecipe, OwnedCookingRecipeType};
        use pumpkin_protocol::java::client::play::CPlaceGhostRecipeDisplay;
        use pumpkin_util::version::JavaMinecraftVersion;

        let use_max = packet.use_max_items;

        let mut click_event = crate::plugin::api::events::player::player_recipe_book_click::PlayerRecipeBookClickEvent::new(
            player.clone(),
            format!("display_{}", packet.recipe_display_id.0),
            use_max,
        );
        click_event = server.plugin_manager.fire_blocking(server, click_event);
        if click_event.cancelled {
            return;
        }

        if player.is_spectator() {
            return;
        }

        let dynamic_recipes = server.recipe_manager.get_dynamic_recipes();
        let Some(recipe) =
            DisplayedRecipe::from_display_id(packet.recipe_display_id.0, &dynamic_recipes)
        else {
            return;
        };
        let placement = PlacementInfo::new(recipe);
        if placement.ingredients.is_empty() {
            return;
        }

        let screen_handler_arc = player
            .current_screen_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (is_furnace, menu) = {
            let handler = screen_handler_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if i32::from(packet.container_id) != i32::from(handler.sync_id())
                || !handler.can_use(player.as_ref())
            {
                return;
            }
            let is_furnace = match (handler.window_type(), recipe) {
                (
                    Some(WindowType::Furnace),
                    DisplayedRecipe::Cooking(CookingRecipeType::Smelting(_))
                    | DisplayedRecipe::DynamicCooking(OwnedCookingRecipeType::Smelting(_)),
                )
                | (
                    Some(WindowType::BlastFurnace),
                    DisplayedRecipe::Cooking(CookingRecipeType::Blasting(_))
                    | DisplayedRecipe::DynamicCooking(OwnedCookingRecipeType::Blasting(_)),
                )
                | (
                    Some(WindowType::Smoker),
                    DisplayedRecipe::Cooking(CookingRecipeType::Smoking(_))
                    | DisplayedRecipe::DynamicCooking(OwnedCookingRecipeType::Smoking(_)),
                ) => true,
                (
                    Some(WindowType::Crafting) | None,
                    DisplayedRecipe::Crafting(_) | DisplayedRecipe::DynamicCrafting(_),
                ) => false,
                _ => return,
            };
            // The result comes first in a crafting menu, the ingredient in a furnace
            let input_slot = usize::from(!is_furnace);
            let Some(slot) = handler.get_behaviour().slots.get(input_slot) else {
                return;
            };
            (is_furnace, slot.get_inventory())
        };

        let (grid_width, grid_height, recipe_matches_placed) = if is_furnace {
            let input = menu.get_stack(0);
            let matches = !input.is_empty() && placement.ingredients[0].match_item(input.item);
            (1, 1, matches)
        } else {
            let Some(grid) = menu.as_any().downcast_ref::<CraftingInventory>() else {
                return;
            };
            let matches = match recipe {
                DisplayedRecipe::Crafting(recipe) => {
                    crafting_recipe_matches(GenericRecipe::Vanilla(recipe), grid)
                }
                DisplayedRecipe::DynamicCrafting(recipe) => {
                    crafting_recipe_matches(GenericRecipe::Dynamic(recipe), grid)
                }
                _ => false,
            };
            (grid.get_width(), grid.get_height(), matches)
        };

        let show_ghost_recipe = RecipePlacer {
            player: player.as_ref(),
            menu: menu.as_ref(),
            grid_width,
            grid_height,
            is_furnace,
        }
        .place_recipe(&placement, recipe_matches_placed, use_max);

        // Clients before 1.21.2 get no recipe book
        if show_ghost_recipe
            && self.version.load() >= JavaMinecraftVersion::V_1_21_2
            && let Ok(data) = self.serialize_packet(&CPlaceGhostRecipeDisplay(
                VarInt(i32::from(packet.container_id)),
                recipe,
            ))
        {
            self.try_enqueue_packet_data(data);
        }

        screen_handler_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send_content_updates();
    }
}
