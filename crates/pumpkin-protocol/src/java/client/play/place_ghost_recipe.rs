use pumpkin_data::packet::clientbound::play::PLACE_GHOST_RECIPE;
use pumpkin_macros::java_packet;

use super::recipe_book_add::write_recipe_display;
use crate::{
    ClientPacket, VarInt, codec::recipe::DisplayedRecipe, packet::MultiVersionJavaPacket,
    ser::NetworkWriteExt,
};
use pumpkin_util::version::JavaMinecraftVersion;

#[java_packet(PLACE_GHOST_RECIPE)]
pub struct CPlaceGhostRecipe<'a> {
    pub window_id: u8,
    pub recipe_id: &'a str,
}

impl<'a> CPlaceGhostRecipe<'a> {
    #[must_use]
    pub const fn new(window_id: u8, recipe_id: &'a str) -> Self {
        Self {
            window_id,
            recipe_id,
        }
    }
}

impl ClientPacket for CPlaceGhostRecipe<'_> {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), crate::ser::WritingError> {
        write.write_container_id(&crate::VarInt(i32::from(self.window_id)), version)?;
        write.write_string(self.recipe_id)?;
        Ok(())
    }
}

/// Shows a recipe the player lacks items for as red ghost items: the container id and the recipe.
///
/// [`CPlaceGhostRecipe`] still writes the recipe id from before 1.21.2. It is part of the plugin
/// WIT, so this is a separate type without `#[java_packet]`, which keeps it out of there.
pub struct CPlaceGhostRecipeDisplay<'a>(pub VarInt, pub DisplayedRecipe<'a>);

impl MultiVersionJavaPacket for CPlaceGhostRecipeDisplay<'_> {
    fn to_id(version: JavaMinecraftVersion) -> i32 {
        PLACE_GHOST_RECIPE.to_id(version)
    }
}

impl ClientPacket for CPlaceGhostRecipeDisplay<'_> {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), crate::ser::WritingError> {
        write.write_container_id(&self.0, version)?;
        write_recipe_display(&mut write, self.1, *version)
    }
}
