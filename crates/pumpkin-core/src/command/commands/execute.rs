#![allow(
    clippy::too_many_lines,
    clippy::collapsible_if,
    clippy::unnecessary_wraps,
    clippy::significant_drop_in_scrutinee,
    clippy::nonminimal_bool,
    clippy::if_not_else,
    clippy::explicit_auto_deref,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::match_same_arms,
    clippy::struct_excessive_bools
)]

use crate::command::argument_builder::{
    ArgumentBuilder, LiteralArgumentBuilder, RequiredArgumentBuilder, argument, command, literal,
};
use crate::command::argument_types::block_predicate::BlockPredicateArgumentType;
use crate::command::argument_types::coordinates::block_pos::BlockPosArgumentType;
use crate::command::argument_types::coordinates::rotation::RotationArgumentType;
use crate::command::argument_types::coordinates::swizzle::SwizzleArgumentType;
use crate::command::argument_types::coordinates::vec3::Vec3ArgumentType;
use crate::command::argument_types::core::double::DoubleArgumentType;
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::entity_anchor::{EntityAnchorArgumentType, EntityAnchorExt};
use crate::command::argument_types::heightmap::{Heightmap, HeightmapArgumentType};
use crate::command::argument_types::identifier::IdentifierArgumentType;
use crate::command::argument_types::item_predicate::{ItemPredicate, ItemPredicateArgumentType};
use crate::command::argument_types::nbt_path::{NbtPath, NbtPathArgumentType};
use crate::command::argument_types::objective::ObjectiveArgumentType;
use crate::command::argument_types::range::{FloatRangeArgumentType, IntRangeArgumentType};
use crate::command::argument_types::resource::{ENTITY_TYPE_ARGUMENT, ResourceArgument};
use crate::command::argument_types::resource_key::{
    BIOME_REGISTRY, DIMENSION_REGISTRY, ResourceKeyArgument,
};
use crate::command::argument_types::resource_or_tag::{ResourceOrTag, ResourceOrTagArgument};
use crate::command::argument_types::score_holder::ScoreHolderArgumentType;
use crate::command::argument_types::slot::SlotsArgumentType;
use crate::command::commands::data::{
    BlockDataAccessor, DataAccessor, EntityDataAccessor, StorageDataAccessor, TargetKind,
};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::attached::{CommandNodeId, NodeId};
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::tree::Tree;
use crate::command::node::{
    CommandExecutor, CommandExecutorResult, RedirectModifier, RedirectModifierResult, Redirection,
};
use crate::entity::EntityBase;
use crate::entity::mob::spawn::{EntitySpawnReason, finalize_spawn};
use crate::entity::r#type::from_type;
use crate::world::scoreboard::Scoreboard;
use crate::world::stopwatches::Stopwatches;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::translation;
use pumpkin_inventory::Inventory;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::PermissionLvl;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use pumpkin_world::chunk::ChunkHeightmapType;
use std::sync::Arc;
use uuid::Uuid;

const DESCRIPTION: &str = "Execute a command with a modified context.";
const PERMISSION: &str = "minecraft:command.execute";

static ERROR_NOT_LOADED: CommandErrorType<0> = CommandErrorType::new(
    translation::java::ARGUMENT_POS_UNLOADED,
    translation::java::ARGUMENT_POS_UNLOADED,
);

static ERROR_INVALID_DIMENSION: CommandErrorType<1> =
    CommandErrorType::new("argument.dimension.invalid", "argument.dimension.invalid");

const ERROR_CONDITIONAL_FAILED: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_EXECUTE_CONDITIONAL_FAIL,
    translation::java::COMMANDS_EXECUTE_CONDITIONAL_FAIL,
);

const ERROR_CONDITIONAL_FAILED_COUNT: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_EXECUTE_CONDITIONAL_FAIL_COUNT,
    translation::java::COMMANDS_EXECUTE_CONDITIONAL_FAIL_COUNT,
);

fn execute_as_modifier(context: &CommandContext) -> crate::command::node::RedirectModifierResult {
    let targets = EntityArgumentType::get_optional_entities(context, "targets")?;
    let mut sources = Vec::new();
    for target in targets {
        let mut source = context.source.as_ref().clone();
        let display_name = target.get_display_name();
        let name = target.get_name().get_text();
        source.entity = Some(target.clone());
        source.name = name;
        source.display_name = display_name;
        sources.push(Arc::new(source));
    }
    Ok(sources)
}

fn execute_at_modifier(context: &CommandContext) -> crate::command::node::RedirectModifierResult {
    let targets = EntityArgumentType::get_optional_entities(context, "targets")?;
    let mut sources = Vec::new();
    for target in targets {
        let entity = target.get_entity();
        let mut source = context.source.as_ref().clone();
        source.position = entity.pos.load();
        source.rotation = Vector2::new(entity.yaw.load(), entity.pitch.load());
        source.world = Some(entity.world.load().clone());
        sources.push(Arc::new(source));
    }
    Ok(sources)
}

fn execute_in_modifier(context: &CommandContext) -> crate::command::node::RedirectModifierResult {
    let dimension_key = ResourceKeyArgument::get_registry_key(
        context,
        "dimension",
        &Identifier::vanilla_static("dimension"),
        &ERROR_INVALID_DIMENSION,
    )?;
    let dimension_name = dimension_key.identifier.to_string();
    let target_world = context.server().world_by_key(&dimension_name);

    target_world.map_or_else(
        || Err(ERROR_INVALID_DIMENSION.create_without_context(TextComponent::text(dimension_name))),
        |target_world| {
            let mut source = context.source.as_ref().clone();
            source.world = Some(target_world);
            Ok(vec![Arc::new(source)])
        },
    )
}

fn execute_positioned_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let pos = Vec3ArgumentType::get_vector3(context, "pos")?;
    let mut source = context.source.as_ref().clone();
    source.position = pos;
    Ok(vec![Arc::new(source)])
}

fn execute_positioned_as_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let targets = EntityArgumentType::get_optional_entities(context, "targets")?;
    let mut sources = Vec::new();
    for target in targets {
        let mut source = context.source.as_ref().clone();
        source.position = target.get_entity().pos.load();
        sources.push(Arc::new(source));
    }
    Ok(sources)
}

fn execute_positioned_over_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let heightmap = *context.get_argument::<Heightmap>("heightmap")?;
    let mut source = context.source.as_ref().clone();
    let pos = source.position;
    let block_x = pos.x.floor() as i32;
    let block_z = pos.z.floor() as i32;

    let world = context.world();
    if !world
        .level
        .is_chunk_loaded(&Vector2::new(block_x >> 4, block_z >> 4))
    {
        return Err(ERROR_NOT_LOADED.create_without_context());
    }
    let top_y = match heightmap {
        Heightmap::WorldSurface => {
            world.get_heightmap_height(ChunkHeightmapType::WorldSurface, block_x, block_z)
        }
        Heightmap::MotionBlocking => {
            world.get_heightmap_height(ChunkHeightmapType::MotionBlocking, block_x, block_z)
        }
        Heightmap::MotionBlockingNoLeaves => {
            world.get_heightmap_height(ChunkHeightmapType::MotionBlockingNoLeaves, block_x, block_z)
        }
        Heightmap::OceanFloor => world.get_ocean_floor_height(block_x, block_z),
    };
    source.position.y = f64::from(top_y + 1);
    Ok(vec![Arc::new(source)])
}

fn execute_rotated_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let rot_coords = RotationArgumentType::get(context, "rot")?;
    let rot = rot_coords.rotation(&context.source);
    let mut source = context.source.as_ref().clone();
    source.rotation = rot;
    Ok(vec![Arc::new(source)])
}

fn execute_rotated_as_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let targets = EntityArgumentType::get_optional_entities(context, "targets")?;
    let mut sources = Vec::new();
    for target in targets {
        let entity = target.get_entity();
        let mut source = context.source.as_ref().clone();
        source.rotation = Vector2::new(entity.yaw.load(), entity.pitch.load());
        sources.push(Arc::new(source));
    }
    Ok(sources)
}

/// The number of matched entities, `None` when there is none.
fn count_entities(context: &CommandContext) -> Result<Option<i32>, CommandSyntaxError> {
    let targets = EntityArgumentType::get_optional_entities(context, "entities")?;
    Ok((!targets.is_empty()).then(|| i32::try_from(targets.len()).unwrap_or(i32::MAX)))
}

fn execute_if_entity_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if count_entities(context)?.is_some() {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_unless_entity_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if count_entities(context)?.is_none() {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

/// Vanilla `Entity.getSlot` for the slot ids of `pumpkin_data::slot_ranges`.
fn entity_slot(entity: &dyn EntityBase, slot: usize) -> Option<ItemStack> {
    if let Some(item) = entity.get_item_entity() {
        return (slot == 0).then(|| {
            item.get_item_stack()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        });
    }
    if let Some(inventory) = entity.get_container_inventory() {
        return (slot < inventory.size()).then(|| inventory.get_stack(slot));
    }
    let equipment = match slot {
        98 => Some(EquipmentSlot::MAIN_HAND),
        99 => Some(EquipmentSlot::OFF_HAND),
        100 => Some(EquipmentSlot::FEET),
        101 => Some(EquipmentSlot::LEGS),
        102 => Some(EquipmentSlot::CHEST),
        103 => Some(EquipmentSlot::HEAD),
        105 => Some(EquipmentSlot::BODY),
        106 => Some(EquipmentSlot::SADDLE),
        _ => None,
    };
    if let Some(player) = entity.get_player() {
        if slot < 36 {
            return Some(player.inventory().get_stack(slot));
        }
        if (200..227).contains(&slot) {
            return Some(player.ender_chest_inventory.get_stack(slot - 200));
        }
    }
    let living = entity.get_living_entity()?;
    let equipment = equipment?;
    if equipment == EquipmentSlot::MAIN_HAND {
        return Some(living.held_item(entity));
    }
    Some(
        living
            .entity_equipment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&equipment),
    )
}

fn matching_count(stack: &ItemStack, predicate: &ItemPredicate) -> i32 {
    if !stack.is_empty() && predicate.test(stack) {
        i32::from(stack.item_count)
    } else {
        0
    }
}

/// Vanilla `execute if items`: the number of matching items, `None` when there are none.
fn count_block_items(context: &CommandContext) -> Result<Option<i32>, CommandSyntaxError> {
    let pos = BlockPosArgumentType::get_block_pos(context, "pos")?;
    let slots = SlotsArgumentType::get(context, "slots")?;
    let predicate = ItemPredicateArgumentType::get(context, "item_predicate")?;
    let inventory = context
        .source
        .world
        .as_ref()
        .and_then(|world| world.get_block_entity(&pos))
        .and_then(crate::block::entities::BlockEntity::get_inventory)
        .ok_or_else(|| ERROR_CONDITIONAL_FAILED.create_without_context())?;
    let count = slots
        .iter()
        .filter(|&&slot| slot < inventory.size())
        .map(|&slot| matching_count(&inventory.get_stack(slot), &predicate))
        .sum::<i32>();
    Ok((count > 0).then_some(count))
}

fn count_entity_items(context: &CommandContext) -> Result<Option<i32>, CommandSyntaxError> {
    let targets = EntityArgumentType::get_optional_entities(context, "entities")?;
    let slots = SlotsArgumentType::get(context, "slots")?;
    let predicate = ItemPredicateArgumentType::get(context, "item_predicate")?;
    let count = targets
        .iter()
        .flat_map(|target| {
            slots
                .iter()
                .filter_map(|&slot| entity_slot(target.as_ref(), slot))
        })
        .map(|stack| matching_count(&stack, &predicate))
        .sum::<i32>();
    Ok((count > 0).then_some(count))
}

fn execute_items_modifier(
    context: &CommandContext,
    expected: bool,
    count: fn(&CommandContext) -> Result<Option<i32>, CommandSyntaxError>,
) -> crate::command::node::RedirectModifierResult {
    Ok(if count(context)?.is_some() == expected {
        vec![context.source.clone()]
    } else {
        vec![]
    })
}

/// The `items (block <pos> | entity <targets>) <slots> <item_predicate>` branch.
fn items_condition(expected: bool) -> LiteralArgumentBuilder {
    let leaf = |count: fn(&CommandContext) -> Result<Option<i32>, CommandSyntaxError>| {
        argument("slots", SlotsArgumentType).then(
            argument("item_predicate", ItemPredicateArgumentType)
                .fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(move |context: &CommandContext| {
                        execute_items_modifier(context, expected, count)
                    })),
                )
                .executes(NumericConditionalExecutor { expected, count }),
        )
    };
    literal("items")
        .then(
            literal("block")
                .then(argument("pos", BlockPosArgumentType).then(leaf(count_block_items))),
        )
        .then(literal("entity").then(
            argument("entities", EntityArgumentType::Entities).then(leaf(count_entity_items)),
        ))
}

fn execute_align_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let swizzle = SwizzleArgumentType::get(context, "axes")?;
    let mut source = context.source.as_ref().clone();

    source.position = swizzle.align(source.position);

    Ok(vec![Arc::new(source)])
}

fn execute_anchored_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let anchor = EntityAnchorArgumentType::get(context, "anchor")?;
    let mut source = context.source.as_ref().clone();
    source.entity_anchor = anchor;
    Ok(vec![Arc::new(source)])
}

fn execute_facing_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let pos = Vec3ArgumentType::get_vector3(context, "pos")?;
    let mut source = context.source.as_ref().clone();

    let dx = pos.x - source.position.x;
    let dy = pos.y - source.position.y;
    let dz = pos.z - source.position.z;

    let xz_dist = dx.hypot(dz);
    let yaw = (dz.atan2(dx).to_degrees() as f32) - 90.0;
    let pitch = -(dy.atan2(xz_dist).to_degrees() as f32);

    source.rotation = Vector2::new(yaw, pitch);
    Ok(vec![Arc::new(source)])
}

fn execute_facing_entity_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let targets = EntityArgumentType::get_optional_entities(context, "targets")?;
    let anchor = EntityAnchorArgumentType::get(context, "anchor")?;
    let mut sources = Vec::new();

    for target in targets {
        let target_pos = anchor.position_at_entity(target.get_entity());
        let mut source = context.source.as_ref().clone();

        let dx = target_pos.x - source.position.x;
        let dy = target_pos.y - source.position.y;
        let dz = target_pos.z - source.position.z;

        let xz_dist = dx.hypot(dz);
        let yaw = (dz.atan2(dx).to_degrees() as f32) - 90.0;
        let pitch = -(dy.atan2(xz_dist).to_degrees() as f32);

        source.rotation = Vector2::new(yaw, pitch);
        sources.push(Arc::new(source));
    }
    Ok(sources)
}

fn execute_if_block_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let pos = BlockPosArgumentType::get_block_pos(context, "pos")?;
    let expected = BlockPredicateArgumentType::get(context, "block")?;

    if let Some(ref world) = context.source.world {
        let state_id = world.get_block_state_id(&pos);
        if expected.test(state_id, || world.get_block_entity_nbt(&pos)) {
            return Ok(vec![context.source.clone()]);
        }
    }
    Ok(vec![])
}

fn execute_unless_block_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let pos = BlockPosArgumentType::get_block_pos(context, "pos")?;
    let expected = BlockPredicateArgumentType::get(context, "block")?;

    if let Some(ref world) = context.source.world {
        let state_id = world.get_block_state_id(&pos);
        if !expected.test(state_id, || world.get_block_entity_nbt(&pos)) {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_if_loaded_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let pos = BlockPosArgumentType::get_block_pos(context, "pos")?;

    if let Some(ref world) = context.source.world
        && world.is_loaded(&pos)
    {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_unless_loaded_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let pos = BlockPosArgumentType::get_block_pos(context, "pos")?;

    if let Some(ref world) = context.source.world {
        if !world.is_loaded(&pos) {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_if_dimension_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let dimension_key = ResourceKeyArgument::get_registry_key(
        context,
        "dimension",
        &Identifier::vanilla_static("dimension"),
        &ERROR_INVALID_DIMENSION,
    )?;
    let dimension_name = dimension_key.identifier.to_string();

    if let Some(ref world) = context.source.world
        && crate::server::Server::world_key(world) == dimension_name
    {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_unless_dimension_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let dimension_key = ResourceKeyArgument::get_registry_key(
        context,
        "dimension",
        &Identifier::vanilla_static("dimension"),
        &ERROR_INVALID_DIMENSION,
    )?;
    let dimension_name = dimension_key.identifier.to_string();

    if let Some(ref world) = context.source.world {
        if world.dimension.minecraft_name != dimension_name {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_if_biome_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let pos = BlockPosArgumentType::get_block_pos(context, "pos")?;
    let biome_arg = context.get_argument::<ResourceOrTag>("biome")?.clone();

    if let Some(ref world) = context.source.world {
        let biome = world.get_biome(&pos);
        let targets = biome_arg.biome_ids();

        if targets.contains(&biome.id) {
            return Ok(vec![context.source.clone()]);
        }
    }
    Ok(vec![])
}

fn execute_unless_biome_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let pos = BlockPosArgumentType::get_block_pos(context, "pos")?;
    let biome_arg = context.get_argument::<ResourceOrTag>("biome")?.clone();

    if let Some(ref world) = context.source.world {
        let biome = world.get_biome(&pos);
        let targets = biome_arg.biome_ids();

        if !targets.contains(&biome.id) {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn get_score_value(
    scoreboard: &Scoreboard,
    target: &str,
    objective: &str,
) -> Result<Option<i32>, CommandSyntaxError> {
    ObjectiveArgumentType::objective_or_error(scoreboard, objective)?;
    Ok(scoreboard
        .get_score(target, objective)
        .map(|score| score.value.0))
}

fn get_score(
    context: &CommandContext,
    target: &str,
    objective: &str,
) -> Result<Option<i32>, CommandSyntaxError> {
    let Some(world) = context.source.world.as_ref() else {
        return Ok(None);
    };
    let scoreboard = world
        .scoreboard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    get_score_value(&scoreboard, target, objective)
}

struct ConditionalExecutor(fn(&CommandContext) -> RedirectModifierResult);

impl CommandExecutor for ConditionalExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        if (self.0)(context)?.is_empty() {
            return Err(ERROR_CONDITIONAL_FAILED.create_without_context());
        }
        context.source.send_feedback(
            TextComponent::translate_cross(
                translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS,
                translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS,
                [],
            ),
            false,
        );
        Ok(1)
    }
}

/// A terminal `if`/`unless` that reports how many things matched, like vanilla's numeric handler.
/// The count is `None` when the test did not match.
struct NumericConditionalExecutor {
    expected: bool,
    count: fn(&CommandContext) -> Result<Option<i32>, CommandSyntaxError>,
}

impl CommandExecutor for NumericConditionalExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let count = (self.count)(context)?;
        match (self.expected, count) {
            (true, Some(count)) => {
                context.source.send_feedback(
                    TextComponent::translate_cross(
                        translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS_COUNT,
                        translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS_COUNT,
                        [TextComponent::text(count.to_string())],
                    ),
                    false,
                );
                Ok(count)
            }
            (false, None) => {
                context.source.send_feedback(
                    TextComponent::translate_cross(
                        translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS,
                        translation::java::COMMANDS_EXECUTE_CONDITIONAL_PASS,
                        [],
                    ),
                    false,
                );
                Ok(1)
            }
            (false, Some(count)) => Err(ERROR_CONDITIONAL_FAILED_COUNT
                .create_without_context(TextComponent::text(count.to_string()))),
            (true, None) => Err(ERROR_CONDITIONAL_FAILED.create_without_context()),
        }
    }
}

fn add_conditional(
    builder: RequiredArgumentBuilder,
    modifier: fn(&CommandContext) -> RedirectModifierResult,
) -> RequiredArgumentBuilder {
    builder
        .fork(
            Redirection::Root,
            RedirectModifier::Custom(Arc::new(modifier)),
        )
        .executes(ConditionalExecutor(modifier))
}

fn execute_if_score_matches_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let range = IntRangeArgumentType::get(context, "range")?;

    if let Some(score) = get_score(context, &target, target_obj)? {
        if range.matches(score) {
            return Ok(vec![context.source.clone()]);
        }
    }
    Ok(vec![])
}

fn execute_unless_score_matches_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let range = IntRangeArgumentType::get(context, "range")?;

    if let Some(score) = get_score(context, &target, target_obj)? {
        if !range.matches(score) {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_if_score_eq_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a == b {
            return Ok(vec![context.source.clone()]);
        }
    }
    Ok(vec![])
}

fn execute_if_score_lt_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a < b {
            return Ok(vec![context.source.clone()]);
        }
    }
    Ok(vec![])
}

fn execute_if_score_le_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a <= b {
            return Ok(vec![context.source.clone()]);
        }
    }
    Ok(vec![])
}

fn execute_if_score_gt_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a > b {
            return Ok(vec![context.source.clone()]);
        }
    }
    Ok(vec![])
}

fn execute_if_score_ge_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a >= b {
            return Ok(vec![context.source.clone()]);
        }
    }
    Ok(vec![])
}

fn execute_unless_score_eq_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a != b {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_unless_score_lt_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a >= b {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_unless_score_le_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a > b {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_unless_score_gt_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a <= b {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

fn execute_unless_score_ge_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let target = ScoreHolderArgumentType::get_score_holder(context, "target")?.name;
    let target_obj = ObjectiveArgumentType::get(context, "targetObjective")?;
    let target_score = get_score(context, &target, target_obj)?;
    let source = ScoreHolderArgumentType::get_score_holder(context, "source")?.name;
    let source_obj = ObjectiveArgumentType::get(context, "sourceObjective")?;

    if let (Some(a), Some(b)) = (target_score, get_score(context, &source, source_obj)?) {
        if a < b {
            return Ok(vec![context.source.clone()]);
        }
    } else {
        return Ok(vec![context.source.clone()]);
    }
    Ok(vec![])
}

/// The number of compared blocks, `None` when the regions differ.
fn count_blocks_match(
    context: &CommandContext,
    masked: bool,
) -> Result<Option<i32>, CommandSyntaxError> {
    let start = BlockPosArgumentType::get_block_pos(context, "start")?;
    let end = BlockPosArgumentType::get_block_pos(context, "end")?;
    let destination = BlockPosArgumentType::get_block_pos(context, "destination")?;

    if let Some(ref world) = context.source.world {
        let min_x = start.0.x.min(end.0.x);
        let max_x = start.0.x.max(end.0.x);
        let min_y = start.0.y.min(end.0.y);
        let max_y = start.0.y.max(end.0.y);
        let min_z = start.0.z.min(end.0.z);
        let max_z = start.0.z.max(end.0.z);

        let dx = destination.0.x - min_x;
        let dy = destination.0.y - min_y;
        let dz = destination.0.z - min_z;

        let mut count = 0i32;
        for y in min_y..=max_y {
            for z in min_z..=max_z {
                for x in min_x..=max_x {
                    let src_pos = BlockPos::new(x, y, z);
                    let dst_pos = BlockPos::new(x + dx, y + dy, z + dz);
                    let src_block = world.get_block(&src_pos);
                    let dst_block = world.get_block(&dst_pos);

                    if masked && src_block.is_air() {
                        continue;
                    }
                    if src_block != dst_block {
                        return Ok(None);
                    }
                    count = count.saturating_add(1);
                }
            }
        }
        return Ok(Some(count));
    }
    Ok(None)
}

fn execute_if_blocks_all_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if count_blocks_match(context, false)?.is_some() {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_if_blocks_masked_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if count_blocks_match(context, true)?.is_some() {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_unless_blocks_all_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if count_blocks_match(context, false)?.is_none() {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_unless_blocks_masked_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if count_blocks_match(context, true)?.is_none() {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn check_data_matches(
    context: &CommandContext,
    is_block: bool,
    is_entity: bool,
) -> Result<bool, CommandSyntaxError> {
    let path = context.get_argument::<NbtPath>("path")?;
    let tags = if is_block {
        let pos = BlockPosArgumentType::get_block_pos(context, "pos")?;
        let world = context.source.world().clone();
        let accessor = BlockDataAccessor::new(pos, world)?;
        let data = accessor.get_data()?;
        path.get(&NbtTag::Compound(data))?
    } else if is_entity {
        let entity = EntityArgumentType::get_entity(context, "target")?;
        let accessor = EntityDataAccessor::new(entity);
        let data = accessor.get_data()?;
        path.get(&NbtTag::Compound(data))?
    } else {
        let id = context.get_argument::<Identifier>("id")?;
        let server = context.server().clone();
        let accessor = StorageDataAccessor::new(id.to_string(), server);
        let data = accessor.get_data()?;
        path.get(&NbtTag::Compound(data))?
    };
    Ok(!tags.is_empty())
}

fn execute_if_data_block_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if check_data_matches(context, true, false)? {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_if_data_entity_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if check_data_matches(context, false, true)? {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_if_data_storage_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if check_data_matches(context, false, false)? {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_unless_data_block_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if !check_data_matches(context, true, false)? {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_unless_data_entity_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if !check_data_matches(context, false, true)? {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_unless_data_storage_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if !check_data_matches(context, false, false)? {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn check_stopwatch_matches(context: &CommandContext) -> Result<bool, CommandSyntaxError> {
    let id = context.get_argument::<Identifier>("id")?;
    let range = FloatRangeArgumentType::get(context, "range")?;
    let stopwatches = context
        .server()
        .stopwatches
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let id_str = id.to_string();
    let Some(stopwatch) = stopwatches.get(&id_str) else {
        return Err(crate::command::commands::stopwatch::ERROR_DOES_NOT_EXIST
            .create_without_context(TextComponent::text(id_str)));
    };
    let now = Stopwatches::current_time();
    let elapsed = stopwatch.elapsed_seconds(now);
    Ok(range.matches(elapsed))
}

fn execute_if_stopwatch_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if check_stopwatch_matches(context)? {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_unless_stopwatch_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    if !check_stopwatch_matches(context)? {
        Ok(vec![context.source.clone()])
    } else {
        Ok(vec![])
    }
}

fn execute_summon_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let entity_type = ResourceArgument::get_summonable_entity_type(context, "entity")?;
    let entity = from_type(
        entity_type,
        context.source.position,
        context.source.world(),
        Uuid::new_v4(),
    );
    finalize_spawn(
        &entity,
        context.source.world(),
        EntitySpawnReason::Command,
        None,
    );
    context.source.world().spawn_entity(entity.clone());
    let mut source = context.source.as_ref().clone();
    source.entity = Some(entity);
    Ok(vec![Arc::new(source)])
}

fn execute_on_owner_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let mut sources = Vec::new();
    if let Some(ref entity) = context.source.entity {
        let world = context.source.world();
        if let Some(mob) = entity.get_mob() {
            if let Some(owner_uuid) = mob.get_owner_uuid() {
                if let Some(owner) = world.get_player_by_uuid(owner_uuid) {
                    let mut source = context.source.as_ref().clone();
                    let name = owner.get_name().get_text();
                    let display_name = owner.get_display_name();
                    source.entity = Some(owner);
                    source.name = name;
                    source.display_name = display_name;
                    sources.push(Arc::new(source));
                }
            }
        }
    }
    Ok(sources)
}

fn execute_on_leasher_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let mut sources = Vec::new();
    if let Some(ref entity) = context.source.entity {
        if let Some(leasher) = entity.get_entity().get_leash_holder() {
            let mut source = context.source.as_ref().clone();
            let name = leasher.get_name().get_text();
            let display_name = leasher.get_display_name();
            source.entity = Some(leasher);
            source.name = name;
            source.display_name = display_name;
            sources.push(Arc::new(source));
        }
    }
    Ok(sources)
}

fn execute_on_target_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let mut sources = Vec::new();
    if let Some(ref entity) = context.source.entity {
        if let Some(mob) = entity.get_mob() {
            if let Some(target) = mob.get_mob_entity().get_target() {
                let mut source = context.source.as_ref().clone();
                let name = target.get_name().get_text();
                let display_name = target.get_display_name();
                source.entity = Some(target);
                source.name = name;
                source.display_name = display_name;
                sources.push(Arc::new(source));
            }
        }
    }
    Ok(sources)
}

fn execute_on_attacker_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let mut sources = Vec::new();
    if let Some(ref entity) = context.source.entity {
        if let Some(living) = entity.get_living_entity()
            && let Some(attacker) = living.get_last_hurt_by_mob()
        {
            let mut source = context.source.as_ref().clone();
            let name = attacker.get_name().get_text();
            let display_name = attacker.get_display_name();
            source.entity = Some(attacker);
            source.name = name;
            source.display_name = display_name;
            sources.push(Arc::new(source));
        }
    }
    Ok(sources)
}

fn execute_on_vehicle_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let mut sources = Vec::new();
    if let Some(ref entity) = context.source.entity {
        if let Some(vehicle) = entity.get_entity().get_vehicle() {
            let mut source = context.source.as_ref().clone();
            let name = vehicle.get_name().get_text();
            let display_name = vehicle.get_display_name();
            source.entity = Some(vehicle);
            source.name = name;
            source.display_name = display_name;
            sources.push(Arc::new(source));
        }
    }
    Ok(sources)
}

fn execute_on_controller_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let mut sources = Vec::new();
    if let Some(ref entity) = context.source.entity {
        if let Some(controller) = entity
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .cloned()
        {
            let mut source = context.source.as_ref().clone();
            let name = controller.get_name().get_text();
            let display_name = controller.get_display_name();
            source.entity = Some(controller);
            source.name = name;
            source.display_name = display_name;
            sources.push(Arc::new(source));
        }
    }
    Ok(sources)
}

fn execute_on_origin_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    execute_on_owner_modifier(context)
}

fn execute_on_passengers_modifier(
    context: &CommandContext,
) -> crate::command::node::RedirectModifierResult {
    let mut sources = Vec::new();
    if let Some(ref entity) = context.source.entity {
        let passengers = entity
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for passenger in passengers {
            let mut source = context.source.as_ref().clone();
            let name = passenger.get_name().get_text();
            let display_name = passenger.get_display_name();
            source.entity = Some(passenger);
            source.name = name;
            source.display_name = display_name;
            sources.push(Arc::new(source));
        }
    }
    Ok(sources)
}

#[allow(clippy::too_many_lines)]
/// Writes the result (or success flag) of the commands that run below an `execute store`.
struct StoreCallback {
    use_result: bool,
    store: Box<dyn Fn(i32) + Send + Sync>,
}

impl pumpkin_command::source::ReturnValueCallable for StoreCallback {
    fn call(&self, value: pumpkin_command::source::ReturnValue) {
        let number = if self.use_result {
            value.result_value()
        } else {
            i32::from(value.success_value())
        };
        (self.store)(number);
    }
}

fn with_store_callback(
    context: &CommandContext,
    use_result: bool,
    store: Box<dyn Fn(i32) + Send + Sync>,
) -> crate::command::node::RedirectModifierResult {
    let callback: pumpkin_command::source::ReturnValueCallback =
        Arc::new(StoreCallback { use_result, store });
    let source = context.source.as_ref().clone().merge_command_result_taker(
        &crate::command::context::command_source::ResultValueTaker(vec![callback]),
    );
    Ok(vec![Arc::new(source)])
}

fn execute_store_score_modifier(
    context: &CommandContext,
    use_result: bool,
) -> crate::command::node::RedirectModifierResult {
    let holders = ScoreHolderArgumentType::get_score_holders(context, "targets")?;
    let objective = ObjectiveArgumentType::get(context, "objective")?.to_string();
    let world = context.world().clone();
    ObjectiveArgumentType::writable_objective_or_error(
        &world
            .scoreboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        &objective,
    )?;
    let names: Vec<String> = holders.iter().map(|holder| holder.name.clone()).collect();
    with_store_callback(
        context,
        use_result,
        Box::new(move |value| {
            let mut scoreboard = world
                .scoreboard
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for name in &names {
                scoreboard.set_score_value(&world, name.clone(), objective.clone(), value);
            }
        }),
    )
}

#[derive(Clone, Copy)]
enum StoreNumberType {
    Byte,
    Short,
    Int,
    Long,
    Float,
    Double,
}

impl StoreNumberType {
    #[allow(clippy::cast_possible_truncation)]
    const fn tag(self, value: f64) -> NbtTag {
        match self {
            Self::Byte => NbtTag::Byte(value as i32 as i8),
            Self::Short => NbtTag::Short(value as i32 as i16),
            Self::Int => NbtTag::Int(value as i32),
            Self::Long => NbtTag::Long(value as i64),
            Self::Float => NbtTag::Float(value as f32),
            Self::Double => NbtTag::Double(value),
        }
    }
}

fn execute_store_data_modifier(
    context: &CommandContext,
    use_result: bool,
    target_kind: TargetKind,
    number_type: StoreNumberType,
) -> crate::command::node::RedirectModifierResult {
    let accessor: Arc<dyn DataAccessor> = Arc::from(target_kind.access(context, "target")?);
    let path = context.get_argument::<NbtPath>("path")?.clone();
    let scale = DoubleArgumentType::get(context, "scale")?;
    with_store_callback(
        context,
        use_result,
        Box::new(move |value| {
            let Ok(data) = accessor.get_data() else {
                return;
            };
            let mut root = NbtTag::Compound(data);
            if path
                .set(&mut root, number_type.tag(f64::from(value) * scale))
                .is_err()
            {
                return;
            }
            if let NbtTag::Compound(updated) = root {
                let _ = accessor.set_data(&updated);
            }
        }),
    )
}

fn store_data_branch(
    use_result: bool,
    name: &'static str,
    target_kind: TargetKind,
    target: crate::command::argument_builder::RequiredArgumentBuilder,
) -> crate::command::argument_builder::LiteralArgumentBuilder {
    let mut types = literal(name);
    let mut path = argument("path", NbtPathArgumentType);
    for (type_name, number_type) in [
        ("byte", StoreNumberType::Byte),
        ("short", StoreNumberType::Short),
        ("int", StoreNumberType::Int),
        ("long", StoreNumberType::Long),
        ("float", StoreNumberType::Float),
        ("double", StoreNumberType::Double),
    ] {
        path = path.then(literal(type_name).then(
            argument("scale", DoubleArgumentType::any()).redirect_with_modifier(
                Redirection::Root,
                RedirectModifier::Custom(Arc::new(move |context| {
                    execute_store_data_modifier(context, use_result, target_kind, number_type)
                })),
            ),
        ));
    }
    types = types.then(target.then(path));
    types
}

fn store_branch(use_result: bool) -> crate::command::argument_builder::LiteralArgumentBuilder {
    literal(if use_result { "result" } else { "success" })
        .then(
            literal("score").then(argument("targets", ScoreHolderArgumentType::Multiple).then(
                argument("objective", ObjectiveArgumentType).redirect_with_modifier(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(move |context| {
                        execute_store_score_modifier(context, use_result)
                    })),
                ),
            )),
        )
        .then(store_data_branch(
            use_result,
            "entity",
            TargetKind::Entity,
            argument("target", EntityArgumentType::Entity),
        ))
        .then(store_data_branch(
            use_result,
            "block",
            TargetKind::Block,
            argument("target", BlockPosArgumentType),
        ))
        .then(store_data_branch(
            use_result,
            "storage",
            TargetKind::Storage,
            argument("target", IdentifierArgumentType),
        ))
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let builder = command("execute", DESCRIPTION)
        .requires(PERMISSION)
        .then(literal("run").redirect(Redirection::Root))
        .then(
            literal("store")
                .then(store_branch(true))
                .then(store_branch(false)),
        )
        .then(
            literal("as").then(argument("targets", EntityArgumentType::Entities).fork(
                Redirection::Root,
                RedirectModifier::Custom(Arc::new(execute_as_modifier)),
            )),
        )
        .then(
            literal("at").then(argument("targets", EntityArgumentType::Entities).fork(
                Redirection::Root,
                RedirectModifier::Custom(Arc::new(execute_at_modifier)),
            )),
        )
        .then(literal("in").then(
            argument("dimension", ResourceKeyArgument(DIMENSION_REGISTRY)).redirect_with_modifier(
                Redirection::Root,
                RedirectModifier::Custom(Arc::new(execute_in_modifier)),
            ),
        ))
        .then(
            literal("positioned")
                .then(
                    literal("as").then(argument("targets", EntityArgumentType::Entities).fork(
                        Redirection::Root,
                        RedirectModifier::Custom(Arc::new(execute_positioned_as_modifier)),
                    )),
                )
                .then(literal("over").then(
                    argument("heightmap", HeightmapArgumentType).redirect_with_modifier(
                        Redirection::Root,
                        RedirectModifier::Custom(Arc::new(execute_positioned_over_modifier)),
                    ),
                ))
                .then(
                    argument("pos", Vec3ArgumentType::Default).redirect_with_modifier(
                        Redirection::Root,
                        RedirectModifier::Custom(Arc::new(execute_positioned_modifier)),
                    ),
                ),
        )
        .then(
            literal("rotated")
                .then(
                    literal("as").then(argument("targets", EntityArgumentType::Entities).fork(
                        Redirection::Root,
                        RedirectModifier::Custom(Arc::new(execute_rotated_as_modifier)),
                    )),
                )
                .then(
                    argument("rot", RotationArgumentType).redirect_with_modifier(
                        Redirection::Root,
                        RedirectModifier::Custom(Arc::new(execute_rotated_modifier)),
                    ),
                ),
        )
        .then(literal("align").then(
            argument("axes", SwizzleArgumentType).redirect_with_modifier(
                Redirection::Root,
                RedirectModifier::Custom(Arc::new(execute_align_modifier)),
            ),
        ))
        .then(literal("anchored").then(
            argument("anchor", EntityAnchorArgumentType).redirect_with_modifier(
                Redirection::Root,
                RedirectModifier::Custom(Arc::new(execute_anchored_modifier)),
            ),
        ))
        .then(
            literal("facing")
                .then(literal("entity").then(
                    argument("targets", EntityArgumentType::Entities).then(
                        argument("anchor", EntityAnchorArgumentType).fork(
                            Redirection::Root,
                            RedirectModifier::Custom(Arc::new(execute_facing_entity_modifier)),
                        ),
                    ),
                ))
                .then(
                    argument("pos", Vec3ArgumentType::Default).redirect_with_modifier(
                        Redirection::Root,
                        RedirectModifier::Custom(Arc::new(execute_facing_modifier)),
                    ),
                ),
        )
        .then(literal("summon").then(
            argument("entity", ENTITY_TYPE_ARGUMENT.clone()).redirect_with_modifier(
                Redirection::Root,
                RedirectModifier::Custom(Arc::new(execute_summon_modifier)),
            ),
        ))
        .then(
            literal("on")
                .then(literal("owner").fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(execute_on_owner_modifier)),
                ))
                .then(literal("leasher").fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(execute_on_leasher_modifier)),
                ))
                .then(literal("target").fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(execute_on_target_modifier)),
                ))
                .then(literal("attacker").fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(execute_on_attacker_modifier)),
                ))
                .then(literal("vehicle").fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(execute_on_vehicle_modifier)),
                ))
                .then(literal("controller").fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(execute_on_controller_modifier)),
                ))
                .then(literal("origin").fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(execute_on_origin_modifier)),
                ))
                .then(literal("passengers").fork(
                    Redirection::Root,
                    RedirectModifier::Custom(Arc::new(execute_on_passengers_modifier)),
                )),
        )
        .then(
            literal("if")
                .then(items_condition(true))
                .then(
                    literal("entity").then(
                        argument("entities", EntityArgumentType::Entities)
                            .fork(
                                Redirection::Root,
                                RedirectModifier::Custom(Arc::new(execute_if_entity_modifier)),
                            )
                            .executes(NumericConditionalExecutor {
                                expected: true,
                                count: count_entities,
                            }),
                    ),
                )
                .then(
                    literal("block").then(
                        argument("pos", BlockPosArgumentType).then(
                            argument("block", BlockPredicateArgumentType)
                                .fork(
                                    Redirection::Root,
                                    RedirectModifier::Custom(Arc::new(execute_if_block_modifier)),
                                )
                                .executes(ConditionalExecutor(execute_if_block_modifier)),
                        ),
                    ),
                )
                .then(
                    literal("loaded").then(
                        argument("pos", BlockPosArgumentType)
                            .fork(
                                Redirection::Root,
                                RedirectModifier::Custom(Arc::new(execute_if_loaded_modifier)),
                            )
                            .executes(ConditionalExecutor(execute_if_loaded_modifier)),
                    ),
                )
                .then(
                    literal("dimension").then(
                        argument("dimension", ResourceKeyArgument(DIMENSION_REGISTRY))
                            .fork(
                                Redirection::Root,
                                RedirectModifier::Custom(Arc::new(execute_if_dimension_modifier)),
                            )
                            .executes(ConditionalExecutor(execute_if_dimension_modifier)),
                    ),
                )
                .then(
                    literal("biome").then(
                        argument("pos", BlockPosArgumentType).then(
                            argument("biome", ResourceOrTagArgument(BIOME_REGISTRY.clone()))
                                .fork(
                                    Redirection::Root,
                                    RedirectModifier::Custom(Arc::new(execute_if_biome_modifier)),
                                )
                                .executes(ConditionalExecutor(execute_if_biome_modifier)),
                        ),
                    ),
                )
                .then(
                    literal("blocks").then(
                        argument("start", BlockPosArgumentType).then(
                            argument("end", BlockPosArgumentType).then(
                                argument("destination", BlockPosArgumentType)
                                    .then(
                                        literal("all")
                                            .fork(
                                                Redirection::Root,
                                                RedirectModifier::Custom(Arc::new(
                                                    execute_if_blocks_all_modifier,
                                                )),
                                            )
                                            .executes(NumericConditionalExecutor {
                                                expected: true,
                                                count: |context| count_blocks_match(context, false),
                                            }),
                                    )
                                    .then(
                                        literal("masked")
                                            .fork(
                                                Redirection::Root,
                                                RedirectModifier::Custom(Arc::new(
                                                    execute_if_blocks_masked_modifier,
                                                )),
                                            )
                                            .executes(NumericConditionalExecutor {
                                                expected: true,
                                                count: |context| count_blocks_match(context, true),
                                            }),
                                    ),
                            ),
                        ),
                    ),
                )
                .then(
                    literal("score").then(
                        argument("target", ScoreHolderArgumentType::Single).then(
                            argument("targetObjective", ObjectiveArgumentType)
                                .then(literal("matches").then(add_conditional(
                                    argument("range", IntRangeArgumentType),
                                    execute_if_score_matches_modifier,
                                )))
                                .then(literal("=").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_if_score_eq_modifier,
                                        ),
                                    ),
                                ))
                                .then(literal("<").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_if_score_lt_modifier,
                                        ),
                                    ),
                                ))
                                .then(literal("<=").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_if_score_le_modifier,
                                        ),
                                    ),
                                ))
                                .then(literal(">").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_if_score_gt_modifier,
                                        ),
                                    ),
                                ))
                                .then(literal(">=").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_if_score_ge_modifier,
                                        ),
                                    ),
                                )),
                        ),
                    ),
                )
                .then(
                    literal("data")
                        .then(
                            literal("block").then(
                                argument("pos", BlockPosArgumentType).then(
                                    argument("path", NbtPathArgumentType)
                                        .fork(
                                            Redirection::Root,
                                            RedirectModifier::Custom(Arc::new(
                                                execute_if_data_block_modifier,
                                            )),
                                        )
                                        .executes(ConditionalExecutor(
                                            execute_if_data_block_modifier,
                                        )),
                                ),
                            ),
                        )
                        .then(
                            literal("entity").then(
                                argument("target", EntityArgumentType::Entity).then(
                                    argument("path", NbtPathArgumentType)
                                        .fork(
                                            Redirection::Root,
                                            RedirectModifier::Custom(Arc::new(
                                                execute_if_data_entity_modifier,
                                            )),
                                        )
                                        .executes(ConditionalExecutor(
                                            execute_if_data_entity_modifier,
                                        )),
                                ),
                            ),
                        )
                        .then(
                            literal("storage").then(
                                argument("id", IdentifierArgumentType).then(
                                    argument("path", NbtPathArgumentType)
                                        .fork(
                                            Redirection::Root,
                                            RedirectModifier::Custom(Arc::new(
                                                execute_if_data_storage_modifier,
                                            )),
                                        )
                                        .executes(ConditionalExecutor(
                                            execute_if_data_storage_modifier,
                                        )),
                                ),
                            ),
                        ),
                )
                .then(
                    literal("stopwatch").then(
                        argument("id", IdentifierArgumentType).then(
                            argument("range", FloatRangeArgumentType)
                                .fork(
                                    Redirection::Root,
                                    RedirectModifier::Custom(Arc::new(
                                        execute_if_stopwatch_modifier,
                                    )),
                                )
                                .executes(ConditionalExecutor(execute_if_stopwatch_modifier)),
                        ),
                    ),
                ),
        )
        .then(
            literal("unless")
                .then(items_condition(false))
                .then(
                    literal("entity").then(
                        argument("entities", EntityArgumentType::Entities)
                            .fork(
                                Redirection::Root,
                                RedirectModifier::Custom(Arc::new(execute_unless_entity_modifier)),
                            )
                            .executes(NumericConditionalExecutor {
                                expected: false,
                                count: count_entities,
                            }),
                    ),
                )
                .then(
                    literal("block").then(
                        argument("pos", BlockPosArgumentType).then(
                            argument("block", BlockPredicateArgumentType)
                                .fork(
                                    Redirection::Root,
                                    RedirectModifier::Custom(Arc::new(
                                        execute_unless_block_modifier,
                                    )),
                                )
                                .executes(ConditionalExecutor(execute_unless_block_modifier)),
                        ),
                    ),
                )
                .then(
                    literal("loaded").then(
                        argument("pos", BlockPosArgumentType)
                            .fork(
                                Redirection::Root,
                                RedirectModifier::Custom(Arc::new(execute_unless_loaded_modifier)),
                            )
                            .executes(ConditionalExecutor(execute_unless_loaded_modifier)),
                    ),
                )
                .then(
                    literal("dimension").then(
                        argument("dimension", ResourceKeyArgument(DIMENSION_REGISTRY))
                            .fork(
                                Redirection::Root,
                                RedirectModifier::Custom(Arc::new(
                                    execute_unless_dimension_modifier,
                                )),
                            )
                            .executes(ConditionalExecutor(execute_unless_dimension_modifier)),
                    ),
                )
                .then(
                    literal("biome").then(
                        argument("pos", BlockPosArgumentType).then(
                            argument("biome", ResourceOrTagArgument(BIOME_REGISTRY.clone()))
                                .fork(
                                    Redirection::Root,
                                    RedirectModifier::Custom(Arc::new(
                                        execute_unless_biome_modifier,
                                    )),
                                )
                                .executes(ConditionalExecutor(execute_unless_biome_modifier)),
                        ),
                    ),
                )
                .then(
                    literal("blocks").then(
                        argument("start", BlockPosArgumentType).then(
                            argument("end", BlockPosArgumentType).then(
                                argument("destination", BlockPosArgumentType)
                                    .then(
                                        literal("all")
                                            .fork(
                                                Redirection::Root,
                                                RedirectModifier::Custom(Arc::new(
                                                    execute_unless_blocks_all_modifier,
                                                )),
                                            )
                                            .executes(NumericConditionalExecutor {
                                                expected: false,
                                                count: |context| count_blocks_match(context, false),
                                            }),
                                    )
                                    .then(
                                        literal("masked")
                                            .fork(
                                                Redirection::Root,
                                                RedirectModifier::Custom(Arc::new(
                                                    execute_unless_blocks_masked_modifier,
                                                )),
                                            )
                                            .executes(NumericConditionalExecutor {
                                                expected: false,
                                                count: |context| count_blocks_match(context, true),
                                            }),
                                    ),
                            ),
                        ),
                    ),
                )
                .then(
                    literal("score").then(
                        argument("target", ScoreHolderArgumentType::Single).then(
                            argument("targetObjective", ObjectiveArgumentType)
                                .then(literal("matches").then(add_conditional(
                                    argument("range", IntRangeArgumentType),
                                    execute_unless_score_matches_modifier,
                                )))
                                .then(literal("=").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_unless_score_eq_modifier,
                                        ),
                                    ),
                                ))
                                .then(literal("<").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_unless_score_lt_modifier,
                                        ),
                                    ),
                                ))
                                .then(literal("<=").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_unless_score_le_modifier,
                                        ),
                                    ),
                                ))
                                .then(literal(">").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_unless_score_gt_modifier,
                                        ),
                                    ),
                                ))
                                .then(literal(">=").then(
                                    argument("source", ScoreHolderArgumentType::Single).then(
                                        add_conditional(
                                            argument("sourceObjective", ObjectiveArgumentType),
                                            execute_unless_score_ge_modifier,
                                        ),
                                    ),
                                )),
                        ),
                    ),
                )
                .then(
                    literal("data")
                        .then(
                            literal("block").then(
                                argument("pos", BlockPosArgumentType).then(
                                    argument("path", NbtPathArgumentType)
                                        .fork(
                                            Redirection::Root,
                                            RedirectModifier::Custom(Arc::new(
                                                execute_unless_data_block_modifier,
                                            )),
                                        )
                                        .executes(ConditionalExecutor(
                                            execute_unless_data_block_modifier,
                                        )),
                                ),
                            ),
                        )
                        .then(
                            literal("entity").then(
                                argument("target", EntityArgumentType::Entity).then(
                                    argument("path", NbtPathArgumentType)
                                        .fork(
                                            Redirection::Root,
                                            RedirectModifier::Custom(Arc::new(
                                                execute_unless_data_entity_modifier,
                                            )),
                                        )
                                        .executes(ConditionalExecutor(
                                            execute_unless_data_entity_modifier,
                                        )),
                                ),
                            ),
                        )
                        .then(
                            literal("storage").then(
                                argument("id", IdentifierArgumentType).then(
                                    argument("path", NbtPathArgumentType)
                                        .fork(
                                            Redirection::Root,
                                            RedirectModifier::Custom(Arc::new(
                                                execute_unless_data_storage_modifier,
                                            )),
                                        )
                                        .executes(ConditionalExecutor(
                                            execute_unless_data_storage_modifier,
                                        )),
                                ),
                            ),
                        ),
                )
                .then(
                    literal("stopwatch").then(
                        argument("id", IdentifierArgumentType).then(
                            argument("range", FloatRangeArgumentType)
                                .fork(
                                    Redirection::Root,
                                    RedirectModifier::Custom(Arc::new(
                                        execute_unless_stopwatch_modifier,
                                    )),
                                )
                                .executes(ConditionalExecutor(execute_unless_stopwatch_modifier)),
                        ),
                    ),
                ),
        );

    let execute_node_id = dispatcher.register(builder);

    set_redirects_to_execute(
        &mut dispatcher.tree,
        NodeId::from(execute_node_id),
        execute_node_id,
    );
}

fn set_redirects_to_execute(tree: &mut Tree, parent: NodeId, execute_id: CommandNodeId) {
    for child_id in tree.get_children(parent) {
        if let Some(redirect) = tree[child_id].redirect()
            && matches!(redirect, Redirection::Root)
            && tree[child_id].name() != "run"
        {
            tree[child_id].set_redirect(Some(Redirection::Local(NodeId::from(execute_id))));
        }
        set_redirects_to_execute(tree, child_id, execute_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::CommandSource;
    use crate::world::scoreboard::{NoTarget, ScoreboardObjective};
    use pumpkin_protocol::java::client::play::RenderType;

    #[test]
    fn score_lookup_distinguishes_missing_objectives_and_scores() {
        let mut scoreboard = Scoreboard::new();
        let error = get_score_value(&scoreboard, "#target", "missing").unwrap_err();
        let message = serde_json::to_value(error.message).unwrap();
        assert_eq!(
            message["translate"],
            translation::java::ARGUMENTS_OBJECTIVE_NOTFOUND
        );
        assert_eq!(message["with"][0]["text"], "missing");

        for criterion in ["dummy", "health"] {
            scoreboard.add_objective(
                &NoTarget,
                ScoreboardObjective::new(
                    criterion,
                    TextComponent::text(criterion),
                    RenderType::Integer,
                    None,
                    criterion,
                ),
            );
            assert_eq!(
                get_score_value(&scoreboard, "#target", criterion).unwrap(),
                None
            );
            assert!(scoreboard.get_score("#target", criterion).is_none());
            for value in [0, -7, i32::MAX] {
                scoreboard.set_score_value(&NoTarget, "#target", criterion, value);
                assert_eq!(
                    get_score_value(&scoreboard, "#target", criterion).unwrap(),
                    Some(value)
                );
            }
        }
    }

    #[test]
    fn add_conditionals_accept_single_score_holders() {
        let mut dispatcher = CommandDispatcher::new();
        register(&mut dispatcher, &PermissionRegistry::default());
        let source = Arc::new(CommandSource::dummy());
        for condition in ["if", "unless"] {
            for holder in ["Fake", "#temp", "$x", "@s", "@e[limit=1]"] {
                for comparison in [
                    "matches 1..",
                    "= @s other",
                    "< @e[limit=1] other",
                    "<= $reference other",
                    "> #reference other",
                    ">= Fake other",
                ] {
                    let input = format!("execute {condition} score {holder} test {comparison}");
                    let result = dispatcher.parse_input(&input, &source);
                    assert!(result.errors.is_empty(), "{input}: {:?}", result.errors);
                    assert_eq!(result.reader.remaining_length(), 0, "{input}");
                    assert!(result.context.build(&input).command.is_some(), "{input}");
                }
            }
        }
    }

    #[test]
    fn add_conditionals_reject_multiple_holder_selectors() {
        let mut dispatcher = CommandDispatcher::new();
        register(&mut dispatcher, &PermissionRegistry::default());
        let source = Arc::new(CommandSource::dummy());
        for condition in ["if", "unless"] {
            for arguments in [
                "@a test matches 1",
                "@e test matches 1",
                "Fake test = @a other",
                "@s test >= @e other",
            ] {
                let input = format!("execute {condition} score {arguments}");
                let result = dispatcher.parse_input(&input, &source);
                assert!(!result.errors.is_empty(), "{input}");
            }
        }
    }
}
