use pumpkin_data::translation;
use pumpkin_nbt::{NbtCompound, tag::NbtTag};
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::function::FunctionArgumentType;
use crate::command::argument_types::nbt::NbtCompoundArgumentType;
use crate::command::argument_types::nbt_path::{NbtPath, NbtPathArgumentType};
use crate::command::commands::data::{TargetKind, get_single_tag, make_target_arg};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::{CommandErrorType, LiteralCommandErrorType};
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::suggestion::provider::{SuggestionProvider, SuggestionProviderResult};
use crate::command::suggestion::suggestions::SuggestionsBuilder;
use crate::data::datapack::FunctionRunError;

const DESCRIPTION: &str = "Runs commands found in the corresponding function files.";
const PERMISSION: &str = "minecraft:command.function";

static ERROR_UNKNOWN_FUNCTION: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENTS_FUNCTION_UNKNOWN,
    translation::java::ARGUMENTS_FUNCTION_UNKNOWN,
);

static ERROR_ARGUMENT_NOT_COMPOUND: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_FUNCTION_ERROR_ARGUMENT_NOT_COMPOUND,
    translation::java::COMMANDS_FUNCTION_ERROR_ARGUMENT_NOT_COMPOUND,
);

static ERROR_FUNCTION_INSTANTIATION_FAILURE: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_FUNCTION_INSTANTIATIONFAILURE,
    translation::java::COMMANDS_FUNCTION_INSTANTIATIONFAILURE,
);

static ERROR_CHAIN_LIMIT_EXCEEDED: LiteralCommandErrorType =
    LiteralCommandErrorType::new("Maximum number of nested function calls reached");

static ERROR_COMMAND_CHAIN_LIMIT_EXCEEDED: LiteralCommandErrorType =
    LiteralCommandErrorType::new("Maximum number of commands in a function chain reached");

struct FunctionSuggestionProvider;

impl SuggestionProvider for FunctionSuggestionProvider {
    fn suggest(
        &self,
        context: &CommandContext,
        mut builder: SuggestionsBuilder,
    ) -> SuggestionProviderResult {
        let server = context.server();
        let function_names = server.datapack_manager.get_function_names();
        for name in function_names {
            builder = builder.suggest(name);
        }
        builder.build()
    }
}

/// Where the macro arguments come from.
#[derive(Clone, Copy)]
enum FunctionArguments {
    None,
    Inline,
    With { kind: TargetKind, has_path: bool },
}

impl FunctionArguments {
    fn get(self, context: &CommandContext) -> Result<Option<NbtCompound>, CommandSyntaxError> {
        match self {
            Self::None => Ok(None),
            Self::Inline => NbtCompoundArgumentType::get(context, "arguments")
                .cloned()
                .map(Some),
            Self::With { kind, has_path } => {
                let accessor = kind.access(context, "source")?;
                if !has_path {
                    return accessor.get_data().map(Some);
                }
                let path = context.get_argument::<NbtPath>("path")?;
                match get_single_tag(path, accessor.as_ref())? {
                    NbtTag::Compound(compound) => Ok(Some(compound)),
                    tag => Err(ERROR_ARGUMENT_NOT_COMPOUND
                        .create_without_context(TextComponent::text(tag_type_name(&tag)))),
                }
            }
        }
    }
}

/// Vanilla `TagType.getName`.
const fn tag_type_name(tag: &NbtTag) -> &'static str {
    match tag {
        NbtTag::End => "END",
        NbtTag::Byte(_) => "BYTE",
        NbtTag::Short(_) => "SHORT",
        NbtTag::Int(_) => "INT",
        NbtTag::Long(_) => "LONG",
        NbtTag::Float(_) => "FLOAT",
        NbtTag::Double(_) => "DOUBLE",
        NbtTag::ByteArray(_) => "BYTE[]",
        NbtTag::String(_) => "STRING",
        NbtTag::List(_) => "LIST",
        NbtTag::Compound(_) => "COMPOUND",
        NbtTag::IntArray(_) => "INT[]",
        NbtTag::LongArray(_) => "LONG[]",
    }
}

struct FunctionExecutor(FunctionArguments);

impl CommandExecutor for FunctionExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let name_str = FunctionArgumentType::get(context, "name")?;
        let arguments = self.0.get(context)?;
        let server = context.server();

        // The rest is out of line, because every nested function keeps this stack frame
        let result = server.datapack_manager.execute_function(
            server,
            &context.source,
            name_str,
            arguments.as_ref(),
        );
        report(context, name_str, result)
    }
}

#[inline(never)]
fn report(
    context: &CommandContext,
    name: &str,
    result: Result<usize, FunctionRunError>,
) -> CommandExecutorResult {
    let executed_count = result.map_err(|error| match error {
        FunctionRunError::ChainLimitExceeded => ERROR_CHAIN_LIMIT_EXCEEDED.create_without_context(),
        FunctionRunError::CommandChainLimitExceeded => {
            ERROR_COMMAND_CHAIN_LIMIT_EXCEEDED.create_without_context()
        }
        FunctionRunError::Instantiation { id, reason } => ERROR_FUNCTION_INSTANTIATION_FAILURE
            .create_without_context(TextComponent::text(id), *reason),
        FunctionRunError::Unknown(_) => {
            ERROR_UNKNOWN_FUNCTION.create_without_context(TextComponent::text(name.to_string()))
        }
    })?;

    let success = if name.starts_with('#') {
        translation::java::COMMANDS_FUNCTION_SUCCESS_MULTIPLE
    } else {
        translation::java::COMMANDS_FUNCTION_SUCCESS_SINGLE
    };
    context.source.send_feedback(
        TextComponent::translate_cross(
            success,
            success,
            [
                TextComponent::text(executed_count.to_string()),
                TextComponent::text(name.to_string()),
            ],
        ),
        true,
    );
    Ok(executed_count as i32)
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let mut with = literal("with");
    for (kind, name) in [
        (TargetKind::Block, "block"),
        (TargetKind::Entity, "entity"),
        (TargetKind::Storage, "storage"),
    ] {
        with = with.then(
            literal(name).then(
                make_target_arg(kind, "source")
                    .executes(FunctionExecutor(FunctionArguments::With {
                        kind,
                        has_path: false,
                    }))
                    .then(
                        argument("path", NbtPathArgumentType).executes(FunctionExecutor(
                            FunctionArguments::With {
                                kind,
                                has_path: true,
                            },
                        )),
                    ),
            ),
        );
    }

    dispatcher.register(
        command("function", DESCRIPTION).requires(PERMISSION).then(
            argument("name", FunctionArgumentType)
                .suggests(FunctionSuggestionProvider)
                .executes(FunctionExecutor(FunctionArguments::None))
                .then(
                    argument("arguments", NbtCompoundArgumentType)
                        .executes(FunctionExecutor(FunctionArguments::Inline)),
                )
                .then(with),
        ),
    );
}
