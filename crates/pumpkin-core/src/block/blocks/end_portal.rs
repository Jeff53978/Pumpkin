use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::block::BlockBehaviour;
use crate::block::GetInsideCollisionShapeArgs;
use crate::block::OnEntityCollisionArgs;
use crate::block::PlacedArgs;
use crate::block::entities::end_portal::EndPortalBlockEntity;
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::plugin::api::events::entity::entity_portal::EntityPortalEvent;
use pumpkin_data::dimension::Dimension;
use pumpkin_macros::pumpkin_block;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;

#[pumpkin_block("minecraft:end_portal")]
pub struct EndPortalBlock;

impl BlockBehaviour for EndPortalBlock {
    fn get_inside_collision_shape(&self, _args: GetInsideCollisionShapeArgs<'_>) -> BoundingBox {
        BoundingBox::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(1.0, 0.75, 1.0))
    }

    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        // Vanilla `EndPortalBlock.entityInside`: players leave the End through a respawn,
        // with the credits first if they never saw them.
        if args.world.dimension == Dimension::THE_END
            && let Some(player) = args
                .world
                .get_player_by_id(args.entity.get_entity().entity_id)
        {
            let entity = player.get_entity();
            if entity.portal_cooldown.load(Ordering::Relaxed) > 0
                || entity.has_vehicle()
                || player.won_game.load(Ordering::Relaxed) != Player::WON_GAME_NONE
            {
                return;
            }
            if let Some(server) = args.world.server.upgrade() {
                let event = server.plugin_manager.fire_blocking(
                    &server,
                    EntityPortalEvent::new(entity.entity_id, *args.position),
                );
                if event.cancelled {
                    return;
                }
            }
            let seen_credits = player.seen_credits.load(Ordering::Relaxed);
            let next = if seen_credits {
                Player::WON_GAME_RESPAWNING
            } else {
                Player::WON_GAME_CREDITS
            };
            if player
                .won_game
                .compare_exchange(
                    Player::WON_GAME_NONE,
                    next,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_err()
            {
                return;
            }
            if seen_credits {
                player.respawn_from_end();
            } else {
                player.seen_credits.store(true, Ordering::Relaxed);
                player.show_end_credits();
            }
            return;
        }
        let target = if args.world.dimension.minecraft_name == Dimension::THE_END.minecraft_name {
            Dimension::OVERWORLD
        } else {
            Dimension::THE_END
        };
        let target_world = args.world.server.upgrade().map_or_else(
            || args.server.get_world_from_dimension(&target),
            |server| server.get_linked_world(args.world, &target),
        );
        if Arc::ptr_eq(&target_world, args.world) {
            return;
        }
        args.entity
            .get_entity()
            .try_use_portal(args.entity, target_world, *args.position);
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        let nbt = EndPortalBlockEntity::create_nbt(*args.position);
        args.world.add_block_entity_nbt(*args.position, &nbt);

        args.world
            .add_block_entity(Arc::new(EndPortalBlockEntity::new(*args.position)));
    }
}
