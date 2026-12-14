use pumpkin_data::translation;
use pumpkin_util::text::TextComponent;

use crate::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::context::command_context::CommandContext;
use crate::errors::command_syntax_error::CommandSyntaxError;
use crate::errors::error_types::CommandErrorType;
use crate::string_reader::StringReader;
use crate::suggestion::suggestions::{Suggestions, SuggestionsBuilder};

const ERROR_INVALID_HEIGHTMAP: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENT_ENUM_INVALID,
    translation::java::ARGUMENT_ENUM_INVALID,
);

const HEIGHTMAPS: [&str; 4] = [
    "world_surface",
    "ocean_floor",
    "motion_blocking",
    "motion_blocking_no_leaves",
];

/// The heightmaps vanilla keeps after world generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heightmap {
    WorldSurface,
    OceanFloor,
    MotionBlocking,
    MotionBlockingNoLeaves,
}

/// Vanilla `HeightmapTypeArgument`.
#[derive(Clone, Copy)]
pub struct HeightmapArgumentType;

impl<S: crate::source::CommandSource> ArgumentType<S> for HeightmapArgumentType {
    type Item = Heightmap;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let start = reader.cursor();
        let name = reader.read_unquoted_string();
        match name.as_str() {
            "world_surface" => Ok(Heightmap::WorldSurface),
            "ocean_floor" => Ok(Heightmap::OceanFloor),
            "motion_blocking" => Ok(Heightmap::MotionBlocking),
            "motion_blocking_no_leaves" => Ok(Heightmap::MotionBlockingNoLeaves),
            _ => {
                reader.set_cursor(start);
                Err(ERROR_INVALID_HEIGHTMAP.create(reader, TextComponent::text(name)))
            }
        }
    }

    fn client_side_parser(&'_ self) -> JavaClientArgumentType {
        JavaClientArgumentType::Heightmap
    }

    fn list_suggestions(
        &self,
        _context: &CommandContext<S>,
        builder: SuggestionsBuilder,
    ) -> Suggestions {
        builder.filter_and_suggest(&HEIGHTMAPS).build()
    }
}
