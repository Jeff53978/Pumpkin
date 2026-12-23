use std::collections::BTreeSet;

use pumpkin_data::{
    item::Item,
    potion_brewing::BREWING_RECIPES,
    recipes::{
        CookingRecipeKind, CookingRecipeType, RECIPES_COOKING, RECIPES_SMITHING_TRANSFORM,
        RECIPES_SMITHING_TRIM, RECIPES_STONECUTTING, RecipeIngredientTypes,
    },
};

use super::recipe_book_add::{
    resolve_item_tag, write_dynamic_ingredient_holderset, write_dynamic_result_slot_display,
    write_ingredient_holderset, write_result_slot_display,
};
use crate::codec::recipe::{DynamicRecipe, OwnedCookingRecipeType, OwnedRecipeIngredient};
use crate::{
    ClientPacket, ServerPacket, VarInt,
    ser::{NetworkReadSliceExt, NetworkWriteExt, ReadingError, WritingError},
};
use pumpkin_data::packet::clientbound::play::UPDATE_RECIPES;
use pumpkin_macros::java_packet;
use pumpkin_util::version::JavaMinecraftVersion;

/// Items a recipe type accepts in one slot (vanilla `RecipePropertySet`).
#[derive(Default)]
struct PropertySet(BTreeSet<u16>);

impl PropertySet {
    fn add_id(&mut self, id: &str) {
        let key = id.strip_prefix("minecraft:").unwrap_or(id);
        self.0
            .extend(Item::from_registry_key(key).map(|item| item.id));
    }

    fn add_tag(&mut self, tag: &str, version: JavaMinecraftVersion) {
        let items = resolve_item_tag(tag, version).unwrap_or_default();
        self.0.extend(items.into_iter().map(|item| item.id));
    }

    fn add(&mut self, ingredient: &RecipeIngredientTypes, version: JavaMinecraftVersion) {
        match ingredient {
            RecipeIngredientTypes::Simple(id) => self.add_id(id),
            RecipeIngredientTypes::Tagged(tag) => self.add_tag(tag, version),
            RecipeIngredientTypes::OneOf(ids) => ids.iter().for_each(|id| self.add_id(id)),
        }
    }

    fn add_dynamic(&mut self, ingredient: &OwnedRecipeIngredient, version: JavaMinecraftVersion) {
        match ingredient {
            OwnedRecipeIngredient::Simple(id) => self.add_id(id),
            OwnedRecipeIngredient::Tagged(tag) => self.add_tag(tag, version),
            OwnedRecipeIngredient::OneOf(ids) => ids.iter().for_each(|id| self.add_id(id)),
        }
    }
}

/// Vanilla `RecipeManager.RECIPE_PROPERTY_SETS`.
#[derive(Default)]
struct PropertySets {
    smithing_base: PropertySet,
    smithing_template: PropertySet,
    smithing_addition: PropertySet,
    furnace_input: PropertySet,
    blast_furnace_input: PropertySet,
    smoker_input: PropertySet,
    campfire_input: PropertySet,
    brewing_input: PropertySet,
    brewing_reagent: PropertySet,
}

impl PropertySets {
    const fn cooking(&mut self, kind: &CookingRecipeKind) -> &mut PropertySet {
        match kind {
            CookingRecipeKind::Smelting => &mut self.furnace_input,
            CookingRecipeKind::Blasting => &mut self.blast_furnace_input,
            CookingRecipeKind::Smoking => &mut self.smoker_input,
            CookingRecipeKind::CampfireCooking => &mut self.campfire_input,
        }
    }

    fn collect(dynamic_recipes: &[DynamicRecipe], version: JavaMinecraftVersion) -> Self {
        let mut sets = Self::default();
        for recipe in RECIPES_SMITHING_TRANSFORM {
            sets.smithing_base.add(&recipe.base, version);
            sets.smithing_template.add(&recipe.template, version);
            sets.smithing_addition.add(&recipe.addition, version);
        }
        for recipe in RECIPES_SMITHING_TRIM {
            sets.smithing_base.add(&recipe.base, version);
            sets.smithing_template.add(&recipe.template, version);
            sets.smithing_addition.add(&recipe.addition, version);
        }
        for recipe in RECIPES_COOKING {
            let (CookingRecipeType::Smelting(cooking)
            | CookingRecipeType::Blasting(cooking)
            | CookingRecipeType::Smoking(cooking)
            | CookingRecipeType::CampfireCooking(cooking)) = recipe;
            sets.cooking(&recipe.into())
                .add(&cooking.ingredient, version);
        }
        for recipe in &BREWING_RECIPES {
            sets.brewing_input.0.insert(recipe.from_item().id);
            sets.brewing_reagent.0.insert(recipe.reagent().id);
        }
        for recipe in dynamic_recipes {
            match recipe {
                DynamicRecipe::SmithingTransform(recipe) => {
                    sets.smithing_base.add_dynamic(&recipe.base, version);
                    sets.smithing_template
                        .add_dynamic(&recipe.template, version);
                    sets.smithing_addition
                        .add_dynamic(&recipe.addition, version);
                }
                DynamicRecipe::SmithingTrim(recipe) => {
                    sets.smithing_base.add_dynamic(&recipe.base, version);
                    sets.smithing_template
                        .add_dynamic(&recipe.template, version);
                    sets.smithing_addition
                        .add_dynamic(&recipe.addition, version);
                }
                DynamicRecipe::Cooking(recipe) => {
                    let (kind, cooking) = match recipe {
                        OwnedCookingRecipeType::Smelting(r) => (CookingRecipeKind::Smelting, r),
                        OwnedCookingRecipeType::Blasting(r) => (CookingRecipeKind::Blasting, r),
                        OwnedCookingRecipeType::Smoking(r) => (CookingRecipeKind::Smoking, r),
                        OwnedCookingRecipeType::CampfireCooking(r) => {
                            (CookingRecipeKind::CampfireCooking, r)
                        }
                    };
                    sets.cooking(&kind)
                        .add_dynamic(&cooking.ingredient, version);
                }
                DynamicRecipe::Brewing(recipe) => {
                    sets.brewing_input.add_id(&recipe.input_item);
                    sets.brewing_reagent.add_id(&recipe.reagent);
                }
                DynamicRecipe::Crafting(_)
                | DynamicRecipe::Stonecutting(_)
                | DynamicRecipe::SpecialCrafting(_) => {}
            }
        }
        sets
    }

    const fn entries(&self) -> [(&'static str, &PropertySet); 9] {
        [
            ("minecraft:smithing_base", &self.smithing_base),
            ("minecraft:smithing_template", &self.smithing_template),
            ("minecraft:smithing_addition", &self.smithing_addition),
            ("minecraft:furnace_input", &self.furnace_input),
            ("minecraft:blast_furnace_input", &self.blast_furnace_input),
            ("minecraft:smoker_input", &self.smoker_input),
            ("minecraft:campfire_input", &self.campfire_input),
            ("minecraft:brewing_input", &self.brewing_input),
            ("minecraft:brewing_reagent", &self.brewing_reagent),
        ]
    }
}

/// Encodes the slot filters and stonecutter recipes the client's menus rely on.
///
/// The stonecutter order has to match the server's, since the client selects by index.
pub fn encode_recipes(
    dynamic_recipes: &[DynamicRecipe],
    version: JavaMinecraftVersion,
) -> Result<Vec<u8>, WritingError> {
    let mut out = Vec::new();
    let sets = PropertySets::collect(dynamic_recipes, version);
    let entries = sets.entries();
    out.write_var_int(&VarInt(entries.len() as i32))?;
    for (name, set) in entries {
        out.write_string(name)?;
        out.write_var_int(&VarInt(set.0.len() as i32))?;
        for id in &set.0 {
            out.write_var_int(&VarInt(i32::from(*id)))?;
        }
    }

    let dynamic: Vec<_> = dynamic_recipes
        .iter()
        .filter_map(|recipe| match recipe {
            DynamicRecipe::Stonecutting(recipe) => Some(recipe),
            _ => None,
        })
        .collect();
    out.write_var_int(&VarInt((RECIPES_STONECUTTING.len() + dynamic.len()) as i32))?;
    for recipe in RECIPES_STONECUTTING {
        write_ingredient_holderset(&mut out, &recipe.ingredient, version)?;
        write_result_slot_display(&mut out, &recipe.result, version)?;
    }
    for recipe in dynamic {
        write_dynamic_ingredient_holderset(&mut out, &recipe.ingredient, version)?;
        write_dynamic_result_slot_display(&mut out, &recipe.result, version)?;
    }
    Ok(out)
}

#[java_packet(UPDATE_RECIPES)]
pub struct CUpdateRecipes<'a> {
    pub raw_data: &'a [u8],
}

impl<'a> CUpdateRecipes<'a> {
    #[must_use]
    pub const fn new(raw_data: &'a [u8]) -> Self {
        Self { raw_data }
    }
}

impl ClientPacket for CUpdateRecipes<'_> {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        _version: &JavaMinecraftVersion,
    ) -> Result<(), WritingError> {
        write.write_slice(self.raw_data)?;
        Ok(())
    }
}

impl<'a> ServerPacket<'a> for CUpdateRecipes<'a> {
    fn read(bytebuf: &mut &'a [u8], _version: &JavaMinecraftVersion) -> Result<Self, ReadingError> {
        let raw_data = bytebuf.read_remaining_slice_borrowed(usize::MAX)?;
        Ok(Self { raw_data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ser::NetworkReadExt;
    use pumpkin_data::packet::CURRENT_MC_VERSION;

    /// The client refuses brewing ingredients that are missing from these sets.
    #[test]
    fn brewing_sets_hold_the_vanilla_ingredients() {
        let data = encode_recipes(&[], CURRENT_MC_VERSION).unwrap();
        let mut read = &data[..];
        let mut sets = std::collections::HashMap::new();
        for _ in 0..read.get_var_int().unwrap().0 {
            let name = read.get_str_borrowed().unwrap();
            let ids: Vec<_> = (0..read.get_var_int().unwrap().0)
                .map(|_| read.get_var_int().unwrap().0)
                .collect();
            sets.insert(name, ids);
        }
        let reagents = &sets["minecraft:brewing_reagent"];
        for item in [&Item::NETHER_WART, &Item::REDSTONE, &Item::DRAGON_BREATH] {
            assert!(reagents.contains(&i32::from(item.id)));
        }
        assert!(!reagents.contains(&i32::from(Item::STICK.id)));
        assert!(sets["minecraft:brewing_input"].contains(&i32::from(Item::POTION.id)));
        assert!(!sets["minecraft:smithing_addition"].is_empty());
        assert!(read.get_var_int().unwrap().0 > 0);
    }
}
