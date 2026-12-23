use pumpkin_data::data_component::DataComponent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::recipes::{CookingRecipeType, CraftingRecipeTypes, RecipeIngredientTypes};
use pumpkin_inventory::Inventory;
use pumpkin_inventory::furnace_like::furnace_like_screen_handler::FurnaceLikeScreenHandler;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_protocol::codec::recipe::{
    DisplayedRecipe, OwnedCookingRecipeType, OwnedCraftingRecipe, OwnedRecipeIngredient,
};

use crate::entity::player::Player;

#[derive(Clone, Copy)]
pub enum GenericIngredient<'a> {
    Vanilla(&'a RecipeIngredientTypes),
    Dynamic(&'a OwnedRecipeIngredient),
}

impl GenericIngredient<'_> {
    #[must_use]
    pub fn match_item(&self, item: &Item) -> bool {
        match self {
            Self::Vanilla(v) => v.match_item(item),
            Self::Dynamic(d) => d.match_item(item),
        }
    }
}

/// Vanilla `PlacementInfo`: what a recipe needs, and where that goes in the grid.
pub struct PlacementInfo<'a> {
    pub ingredients: Vec<GenericIngredient<'a>>,
    /// Index into `ingredients` for each cell of the recipe, row by row.
    cells: Vec<Option<usize>>,
    /// Width and height of a shaped recipe. Others fill the grid from the first slot.
    size: Option<(usize, usize)>,
}

impl<'a> PlacementInfo<'a> {
    #[must_use]
    pub fn new(recipe: DisplayedRecipe<'a>) -> Self {
        match recipe {
            DisplayedRecipe::Crafting(CraftingRecipeTypes::CraftingShaped {
                pattern, key, ..
            }) => Self::shaped(pattern.iter().copied(), |ch| {
                key.iter()
                    .find(|(k, _)| *k == ch)
                    .map(|(_, ingredient)| GenericIngredient::Vanilla(ingredient))
            }),
            DisplayedRecipe::DynamicCrafting(OwnedCraftingRecipe::Shaped {
                pattern, key, ..
            }) => Self::shaped(pattern.iter().map(String::as_str), |ch| {
                key.iter()
                    .find(|(k, _)| *k == ch)
                    .map(|(_, ingredient)| GenericIngredient::Dynamic(ingredient))
            }),
            DisplayedRecipe::Crafting(CraftingRecipeTypes::CraftingShapeless {
                ingredients,
                ..
            }) => Self::unshaped(ingredients.iter().map(GenericIngredient::Vanilla).collect()),
            DisplayedRecipe::DynamicCrafting(OwnedCraftingRecipe::Shapeless {
                ingredients,
                ..
            }) => Self::unshaped(ingredients.iter().map(GenericIngredient::Dynamic).collect()),
            DisplayedRecipe::Crafting(CraftingRecipeTypes::CraftingTransmute {
                input,
                material,
                material_count,
                ..
            }) => {
                let mut ingredients = vec![GenericIngredient::Vanilla(input)];
                ingredients.resize(
                    1 + usize::from(material_count.0.max(1)),
                    GenericIngredient::Vanilla(material),
                );
                Self::unshaped(ingredients)
            }
            DisplayedRecipe::Crafting(
                CraftingRecipeTypes::CraftingDecoratedPot { .. }
                | CraftingRecipeTypes::CraftingSpecial(_),
            ) => Self::unshaped(Vec::new()),
            DisplayedRecipe::Cooking(
                CookingRecipeType::Smelting(recipe)
                | CookingRecipeType::Blasting(recipe)
                | CookingRecipeType::Smoking(recipe)
                | CookingRecipeType::CampfireCooking(recipe),
            ) => Self::unshaped(vec![GenericIngredient::Vanilla(&recipe.ingredient)]),
            DisplayedRecipe::DynamicCooking(
                OwnedCookingRecipeType::Smelting(recipe)
                | OwnedCookingRecipeType::Blasting(recipe)
                | OwnedCookingRecipeType::Smoking(recipe)
                | OwnedCookingRecipeType::CampfireCooking(recipe),
            ) => Self::unshaped(vec![GenericIngredient::Dynamic(&recipe.ingredient)]),
        }
    }

    fn shaped<'p>(
        pattern: impl Iterator<Item = &'p str>,
        ingredient_for: impl Fn(char) -> Option<GenericIngredient<'a>>,
    ) -> Self {
        let mut ingredients = Vec::new();
        let mut cells = Vec::new();
        let (mut width, mut height) = (0, 0);
        for row in pattern {
            width = width.max(row.chars().count());
            height += 1;
            for ch in row.chars() {
                let ingredient = if ch == ' ' { None } else { ingredient_for(ch) };
                cells.push(ingredient.map(|ingredient| {
                    ingredients.push(ingredient);
                    ingredients.len() - 1
                }));
            }
        }
        Self {
            ingredients,
            cells,
            size: Some((width, height)),
        }
    }

    fn unshaped(ingredients: Vec<GenericIngredient<'a>>) -> Self {
        Self {
            cells: (0..ingredients.len()).map(Some).collect(),
            ingredients,
            size: None,
        }
    }

    /// Vanilla `PlaceRecipeHelper.placeRecipe`: pairs of grid slot and ingredient index. Shaped
    /// recipes under half the grid size are centered.
    fn grid_slots(&self, grid_width: usize, grid_height: usize) -> Vec<(usize, usize)> {
        let (width, height) = self.size.unwrap_or((grid_width, grid_height));
        let start = |size: usize, grid_size: usize| {
            if size * 2 < grid_size {
                (grid_size - size) / 2
            } else {
                0
            }
        };
        let start_x = start(width, grid_width);
        let mut cells = self.cells.iter();
        let mut slots = Vec::with_capacity(self.ingredients.len());
        for y in start(height, grid_height)..grid_height {
            for x in start_x..(start_x + width).min(grid_width) {
                let Some(cell) = cells.next() else {
                    return slots;
                };
                if let Some(ingredient) = cell {
                    slots.push((y * grid_width + x, *ingredient));
                }
            }
        }
        slots
    }
}

/// Vanilla `Inventory.isUsableForCrafting`.
fn is_usable_for_crafting(stack: &ItemStack) -> bool {
    stack.get_damage() == 0
        && !stack.has_enchantments()
        && !stack.has_data_component(DataComponent::CustomName)
}

/// Vanilla `StackedItemContents`: the items that can go into a recipe.
#[derive(Default)]
struct StackedItemContents {
    amounts: Vec<(&'static Item, u32)>,
}

impl StackedItemContents {
    fn account_simple_stack(&mut self, stack: &ItemStack) {
        if is_usable_for_crafting(stack) {
            self.account_stack(stack);
        }
    }

    fn account_stack(&mut self, stack: &ItemStack) {
        if stack.is_empty() {
            return;
        }
        let count = u32::from(stack.item_count.min(stack.get_max_stack_size()));
        if let Some((_, amount)) = self
            .amounts
            .iter_mut()
            .find(|(item, _)| item.id == stack.item.id)
        {
            *amount += count;
        } else {
            self.amounts.push((stack.item, count));
        }
    }

    /// Vanilla `StackedContents.tryPick`: an item for every ingredient, with enough of each to
    /// craft `amount` times.
    fn try_pick(
        &self,
        ingredients: &[GenericIngredient<'_>],
        amount: u32,
    ) -> Option<Vec<&'static Item>> {
        // How many more ingredients each item can serve
        let mut left: Vec<u32> = self
            .amounts
            .iter()
            .map(|(_, count)| count / amount)
            .collect();
        let mut assigned = vec![None; ingredients.len()];
        for ingredient in 0..ingredients.len() {
            let mut visited = vec![false; left.len()];
            if !self.assign(
                ingredients,
                ingredient,
                &mut left,
                &mut assigned,
                &mut visited,
            ) {
                return None;
            }
        }
        assigned
            .into_iter()
            .map(|item| item.map(|item: usize| self.amounts[item].0))
            .collect()
    }

    /// Gives `ingredient` an item, moving other ingredients to another item when that frees one.
    fn assign(
        &self,
        ingredients: &[GenericIngredient<'_>],
        ingredient: usize,
        left: &mut [u32],
        assigned: &mut [Option<usize>],
        visited: &mut [bool],
    ) -> bool {
        for item in 0..self.amounts.len() {
            if visited[item] || !ingredients[ingredient].match_item(self.amounts[item].0) {
                continue;
            }
            visited[item] = true;
            if left[item] > 0 {
                left[item] -= 1;
                assigned[ingredient] = Some(item);
                return true;
            }
            for other in 0..ingredients.len() {
                if assigned[other] == Some(item)
                    && self.assign(ingredients, other, left, assigned, visited)
                {
                    assigned[ingredient] = Some(item);
                    return true;
                }
            }
        }
        false
    }

    /// Vanilla `StackedItemContents.getBiggestCraftableStack`.
    fn biggest_craftable_stack(&self, ingredients: &[GenericIngredient<'_>]) -> u32 {
        let mut min = 0;
        let mut max = self
            .amounts
            .iter()
            .map(|(_, count)| *count)
            .max()
            .unwrap_or(0);
        while min < max {
            let amount = (min + max).div_ceil(2);
            if self.try_pick(ingredients, amount).is_some() {
                min = amount;
            } else {
                max = amount - 1;
            }
        }
        min
    }
}

/// Vanilla `ServerPlaceRecipe`: moves the items for a clicked recipe into the open menu.
pub struct RecipePlacer<'a> {
    pub player: &'a Player,
    /// The crafting grid, or the furnace.
    pub menu: &'a dyn Inventory,
    pub grid_width: usize,
    pub grid_height: usize,
    pub is_furnace: bool,
}

impl RecipePlacer<'_> {
    /// Returns whether the client has to show the recipe as ghost items instead.
    pub fn place_recipe(
        &self,
        placement: &PlacementInfo<'_>,
        recipe_matches_placed: bool,
        use_max_items: bool,
    ) -> bool {
        if !self.player.is_creative() && !self.test_clear_grid() {
            return false;
        }

        let mut available = StackedItemContents::default();
        for stack in self
            .player
            .inventory
            .main_inventory
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
        {
            available.account_simple_stack(stack);
        }
        for slot in 0..self.menu.size() {
            let stack = self.menu.get_stack(slot);
            if self.is_furnace {
                available.account_stack(&stack);
            } else {
                available.account_simple_stack(&stack);
            }
        }

        if available.try_pick(&placement.ingredients, 1).is_none() {
            self.clear_grid();
            return true;
        }
        self.fill_grid(placement, &available, recipe_matches_placed, use_max_items);
        false
    }

    fn fill_grid(
        &self,
        placement: &PlacementInfo<'_>,
        available: &StackedItemContents,
        recipe_matches_placed: bool,
        use_max_items: bool,
    ) {
        let ingredients = &placement.ingredients;
        let biggest = available.biggest_craftable_stack(ingredients);
        let placed: Vec<ItemStack> = (0..self.grid_size())
            .map(|slot| self.menu.get_stack(slot))
            .filter(|stack| recipe_matches_placed && !stack.is_empty())
            .collect();
        if placed.iter().any(|stack| {
            biggest.min(u32::from(stack.get_max_stack_size())) <= u32::from(stack.item_count)
        }) {
            return;
        }

        let smallest_placed = placed.iter().map(|stack| u32::from(stack.item_count)).min();
        let amount = if use_max_items {
            biggest
        } else {
            smallest_placed.map_or(1, |count| count + 1)
        };
        let Some(mut items) = available.try_pick(ingredients, amount) else {
            return;
        };
        let clamped = items
            .iter()
            .map(|item| u32::from(ItemStack::new(1, item).get_max_stack_size()))
            .fold(amount, u32::min);
        if clamped != amount {
            let Some(adjusted) = available.try_pick(ingredients, clamped) else {
                return;
            };
            items = adjusted;
        }

        self.clear_grid();
        for (slot, ingredient) in placement.grid_slots(self.grid_width, self.grid_height) {
            let taken =
                take_crafting_ingredient(&self.player.inventory, items[ingredient], clamped as u8);
            if !taken.is_empty() {
                self.menu.set_stack(slot, taken);
            }
        }
    }

    const fn grid_size(&self) -> usize {
        self.grid_width * self.grid_height
    }

    fn clear_grid(&self) {
        let result_slot = self
            .is_furnace
            .then_some(FurnaceLikeScreenHandler::RESULT_SLOT);
        for slot in (0..self.grid_size()).chain(result_slot) {
            let stack = self.menu.get_stack(slot);
            self.menu.set_stack(slot, ItemStack::EMPTY.clone());
            if !stack.is_empty() {
                self.player.inventory.offer(stack, false, self.player);
            }
        }
    }

    /// Whether everything in the grid fits back into the inventory.
    fn test_clear_grid(&self) -> bool {
        let inventory = &self.player.inventory;
        let free_slots = inventory
            .main_inventory
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|stack| stack.is_empty())
            .count();
        let mut new_stacks: Vec<ItemStack> = Vec::new();
        for slot in 0..self.grid_size() {
            let stack = self.menu.get_stack(slot);
            if stack.is_empty() || inventory.get_occupied_slot_with_room_for_stack(&stack) != -1 {
                continue;
            }
            if let Some(existing) = new_stacks.iter_mut().find(|existing| {
                existing.item.id == stack.item.id
                    && existing.item_count + stack.item_count <= existing.get_max_stack_size()
            }) {
                existing.item_count += stack.item_count;
            } else if new_stacks.len() < free_slots {
                new_stacks.push(stack);
            } else {
                return false;
            }
        }
        true
    }
}

/// Vanilla `ServerPlaceRecipe.moveItemToGrid`, repeated until `count` items are taken.
fn take_crafting_ingredient(
    inventory: &PlayerInventory,
    item: &'static Item,
    count: u8,
) -> ItemStack {
    let mut taken = ItemStack::EMPTY.clone();
    let mut main_inventory = inventory
        .main_inventory
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for stack in main_inventory.iter_mut() {
        if stack.is_empty() || stack.item.id != item.id || !is_usable_for_crafting(stack) {
            continue;
        }
        if taken.is_empty() {
            taken = stack.split(count);
        } else if taken.are_items_and_components_equal(stack) {
            taken.item_count += stack.split(count - taken.item_count).item_count;
        }
        if taken.item_count >= count {
            break;
        }
    }
    taken
}
