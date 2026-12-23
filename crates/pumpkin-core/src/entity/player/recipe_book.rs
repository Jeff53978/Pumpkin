use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::java::client::play::CRecipeBookSettings;

/// Vanilla `ServerRecipeBook.RECIPE_BOOK_TAG`.
pub const RECIPE_BOOK_TAG: &str = "recipeBook";

/// NBT names of the open and filter flags, in the order of vanilla `RecipeBookType`.
const TYPE_SETTINGS_KEYS: [(&str, &str); 4] = [
    ("isGuiOpen", "isFilteringCraftable"),
    ("isFurnaceGuiOpen", "isFurnaceFilteringCraftable"),
    (
        "isBlastingFurnaceGuiOpen",
        "isBlastingFurnaceFilteringCraftable",
    ),
    ("isSmokerGuiOpen", "isSmokerFilteringCraftable"),
];

/// Vanilla `RecipeBookSettings.TypeSettings`.
#[derive(Clone, Copy, Default)]
struct TypeSettings {
    open: bool,
    filtering: bool,
}

/// The saved part of vanilla `ServerRecipeBook`.
#[derive(Default)]
pub struct RecipeBook {
    settings: [TypeSettings; TYPE_SETTINGS_KEYS.len()],
    /// Every recipe is unlocked for every player, so these lists are only kept for the save file.
    known: Vec<NbtTag>,
    highlight: Vec<NbtTag>,
}

impl RecipeBook {
    /// `book_type` is the ordinal of vanilla `RecipeBookType`, unknown ones are ignored.
    pub fn set_book_setting(&mut self, book_type: i32, open: bool, filtering: bool) {
        if let Some(settings) = usize::try_from(book_type)
            .ok()
            .and_then(|index| self.settings.get_mut(index))
        {
            *settings = TypeSettings { open, filtering };
        }
    }

    #[must_use]
    pub const fn settings_packet(&self) -> CRecipeBookSettings {
        let [crafting, furnace, blast_furnace, smoker] = self.settings;
        CRecipeBookSettings {
            crafting_open: crafting.open,
            crafting_filtering: crafting.filtering,
            furnace_open: furnace.open,
            furnace_filtering: furnace.filtering,
            blast_furnace_open: blast_furnace.open,
            blast_furnace_filtering: blast_furnace.filtering,
            smoker_open: smoker.open,
            smoker_filtering: smoker.filtering,
        }
    }

    #[must_use]
    pub fn from_nbt(nbt: &NbtCompound) -> Self {
        let recipes = |key: &str| {
            nbt.get_list(key)
                .map(<[NbtTag]>::to_vec)
                .unwrap_or_default()
        };
        Self {
            settings: TYPE_SETTINGS_KEYS.map(|(open, filtering)| TypeSettings {
                open: nbt.get_bool(open).unwrap_or(false),
                filtering: nbt.get_bool(filtering).unwrap_or(false),
            }),
            known: recipes("recipes"),
            highlight: recipes("toBeDisplayed"),
        }
    }

    #[must_use]
    pub fn to_nbt(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        for ((open, filtering), settings) in TYPE_SETTINGS_KEYS.into_iter().zip(self.settings) {
            nbt.put_bool(open, settings.open);
            nbt.put_bool(filtering, settings.filtering);
        }
        // Vanilla drops the whole book when one of the lists is missing
        nbt.put_list("recipes", self.known.clone());
        nbt.put_list("toBeDisplayed", self.highlight.clone());
        nbt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_recipe_book_survives_a_relog() {
        let mut saved = NbtCompound::new();
        saved.put_bool("isGuiOpen", true);
        saved.put_bool("isBlastingFurnaceFilteringCraftable", true);
        let torch = vec![NbtTag::String("minecraft:torch".into())];
        saved.put_list("recipes", torch.clone());
        saved.put_list("toBeDisplayed", torch.clone());

        let mut book = RecipeBook::from_nbt(&saved);
        book.set_book_setting(3, true, false);
        let saved = book.to_nbt();
        let packet = RecipeBook::from_nbt(&saved).settings_packet();

        assert!(packet.crafting_open && !packet.crafting_filtering);
        assert!(!packet.furnace_open && !packet.furnace_filtering);
        assert!(!packet.blast_furnace_open && packet.blast_furnace_filtering);
        assert!(packet.smoker_open && !packet.smoker_filtering);
        assert_eq!(saved.get_list("recipes"), Some(torch.as_slice()));
        assert_eq!(saved.get_list("toBeDisplayed"), Some(torch.as_slice()));
    }
}
