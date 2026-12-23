use std::sync::Arc;

use crate::block::entities::end_gateway::GatewayExit;
use pumpkin_data::Block;
use pumpkin_data::block_properties::{HorizontalAxis, NetherPortalLikeProperties};
use pumpkin_data::dimension::Dimension;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockFlags;

use super::World;

pub mod end;
pub mod nether;
pub mod poi;

pub use nether::{NetherPortal, PortalSearchResult};
pub use poi::PortalPoiStorage;

#[derive(Clone)]
pub struct SourcePortalInfo {
    pub lower_corner: BlockPos,
    pub axis: HorizontalAxis,
    pub width: u32,
    pub height: u32,
}

impl From<&PortalSearchResult> for SourcePortalInfo {
    fn from(result: &PortalSearchResult) -> Self {
        Self {
            lower_corner: result.lower_corner,
            axis: result.axis,
            width: result.width,
            height: result.height,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PortalType {
    Nether,
    End,
    EndGateway,
}

/// Where a finished lookup leads. A gateway places its exit on the world tick.
pub(crate) enum PortalDestination {
    Ready(TeleportTransition),
    Gateway(Arc<()>, Option<GatewayExit>),
}

impl PortalType {
    /// Loads the chunks around the exit while the entity still waits in the portal, so the
    /// teleport itself does not wait for chunk generation.
    pub fn prewarm_destination(
        &self,
        current_level: &World,
        dest_world: &Arc<World>,
        entity_pos: Vector3<f64>,
    ) {
        if !matches!(self, Self::Nether) {
            return;
        }
        let scale =
            current_level.dimension.coordinate_scale / dest_world.dimension.coordinate_scale;
        let (x, z) = {
            let worldborder = dest_world
                .worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            worldborder.clamp_block(
                (entity_pos.x * scale).floor() as i32,
                (entity_pos.z * scale).floor() as i32,
            )
        };
        let center = Vector2::new(x >> 4, z >> 4);
        let Some(server) = dest_world.server.upgrade() else {
            return;
        };
        let dest_world = dest_world.clone();
        server.spawn_task(async move {
            futures::future::join_all((-2..=2).flat_map(|dx| {
                let level = &dest_world.level;
                (-2..=2).map(move |dz| {
                    level.get_or_fetch_chunk(Vector2::new(center.x + dx, center.y + dz), |_| ())
                })
            }))
            .await;
        });
    }

    pub fn get_portal_transition_time(
        &self,
        current_world: &World,
        entity: &dyn crate::entity::EntityBase,
    ) -> u32 {
        match self {
            Self::End | Self::EndGateway => 0,
            Self::Nether => {
                let entity_type = entity.get_entity().entity_type;
                let level_info = current_world.level_info.load();
                match entity_type.id {
                    id if id == pumpkin_data::entity::EntityType::PLAYER.id => (current_world
                        .get_player_by_id(entity.get_entity().entity_id))
                    .map_or(80, |player| match player.gamemode.load() {
                        pumpkin_util::GameMode::Creative => {
                            level_info.game_rules.players_nether_portal_creative_delay as u32
                        }
                        _ => level_info.game_rules.players_nether_portal_default_delay as u32,
                    }),
                    _ => 0,
                }
            }
        }
    }

    #[expect(clippy::too_many_lines)]
    pub async fn get_portal_destination(
        &self,
        current_level: &World,
        dest_world: Arc<World>,
        caller: &dyn crate::entity::EntityBase,
        entry_pos: BlockPos,
        source_portal: Option<&SourcePortalInfo>,
    ) -> Option<TeleportTransition> {
        match self {
            // Gateways look for their exit through `EndGatewayBlockEntity::prepare_exit`.
            Self::EndGateway => None,
            Self::End => {
                let is_end_portal = dest_world.dimension == Dimension::THE_END
                    || current_level.dimension == Dimension::THE_END;

                if is_end_portal {
                    if dest_world.dimension == Dimension::THE_END {
                        // Entering the End: spawn on the obsidian platform at (100, 49, 0) for players, or (100, 50, 0) for other entities
                        let is_player = caller
                            .get_living_entity()
                            .is_some_and(crate::entity::living::LivingEntity::is_player);
                        let y = if is_player { 49.0 } else { 50.0 };

                        let platform_pos = BlockPos::new(100, 49, 0);

                        // Ensure chunks covering the platform are loaded/generated
                        let center = platform_pos.chunk_position();
                        let north = platform_pos.add(0, 0, -2).chunk_position();
                        for pos in [center, north] {
                            dest_world.level.try_get_or_fetch_chunk(pos, |_| ()).await?;
                        }

                        // Vanilla `EndPlatformFeature.createEndPlatform(level, pos, true)`.
                        for dz in -2..=2 {
                            for dx in -2..=2 {
                                for dy in -1..3 {
                                    let block = if dy == -1 {
                                        &Block::OBSIDIAN
                                    } else {
                                        &Block::AIR
                                    };
                                    let target_pos = BlockPos::new(
                                        platform_pos.0.x + dx,
                                        platform_pos.0.y + dy,
                                        platform_pos.0.z + dz,
                                    );
                                    if dest_world.get_block(&target_pos) == block {
                                        continue;
                                    }
                                    dest_world.break_block_naturally(
                                        &target_pos,
                                        None,
                                        true,
                                        BlockFlags::NOTIFY_ALL,
                                    );
                                    dest_world.set_block_state(
                                        &target_pos,
                                        block.default_state.id,
                                        BlockFlags::NOTIFY_ALL,
                                    );
                                }
                            }
                        }

                        Some(TeleportTransition {
                            new_world: dest_world,
                            position: Vector3::new(100.5f64, y, 0.5f64),
                            yaw: Some(90.0f32),
                            pitch: None,
                            relative_rotation: false,
                            missing_respawn_block: false,
                        })
                    } else {
                        // Leaving the End through the exit portal, also once a Java
                        // player's credits end (`Player::finish_end_credits`).
                        // Also a player watching the credits, which is out of the level.
                        let player = caller.get_player();
                        let mut missing_respawn_block = false;
                        // Vanilla `findRespawnPositionAndUseSpawnBlock(false)`: the respawn
                        // point while its block is valid, without using up an anchor charge.
                        // One in a world that is not loaded counts as none.
                        if let Some(player) = player
                            && let Some(server) = current_level.server.upgrade()
                        {
                            let respawn_dimension = player
                                .respawn_point
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .as_ref()
                                .map(|point| point.dimension.clone());
                            if let Some(dimension) = respawn_dimension
                                && server.get_loaded_world(&dimension).is_some()
                            {
                                if let Some(respawn) = player.calculate_respawn_point(false).await
                                    && let Some(respawn_world) =
                                        server.get_loaded_world(&respawn.dimension)
                                {
                                    return Some(TeleportTransition {
                                        new_world: respawn_world,
                                        position: respawn.position,
                                        yaw: Some(respawn.yaw),
                                        pitch: Some(respawn.pitch),
                                        relative_rotation: false,
                                        missing_respawn_block: false,
                                    });
                                }
                                missing_respawn_block = true;
                            }
                        }

                        let info = dest_world.level_info.load();
                        let position = Vector3::new(
                            f64::from(info.spawn_x) + 0.5,
                            f64::from(info.spawn_y),
                            f64::from(info.spawn_z) + 0.5,
                        );
                        let (spawn_yaw, spawn_pitch) = (info.spawn_yaw, info.spawn_pitch);
                        drop(info);
                        Some(TeleportTransition {
                            new_world: dest_world,
                            position,
                            yaw: Some(spawn_yaw),
                            pitch: Some(spawn_pitch),
                            // A player faces the spawn angle; any other entity turns by it.
                            relative_rotation: player.is_none(),
                            missing_respawn_block,
                        })
                    }
                } else {
                    None
                }
            }
            Self::Nether => {
                let pos = caller.get_entity().pos.load();
                let dimensions = caller.get_entity().entity_dimension.load();
                let scale_factor_new = dest_world.dimension.coordinate_scale;
                let scale_factor_current = current_level.dimension.coordinate_scale;

                let teleportation_scale = scale_factor_current / scale_factor_new;
                let (clamped_x, clamped_z) = {
                    let worldborder = dest_world
                        .worldborder
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    worldborder.clamp_block(
                        (pos.x * teleportation_scale).floor() as i32,
                        (pos.z * teleportation_scale).floor() as i32,
                    )
                };

                let approximate_exit_pos =
                    BlockPos::new(clamped_x, pos.y.floor() as i32, clamped_z);
                // Vanilla `getExitPortal`: the axis of the block the entity entered by,
                // as it is now, or X if that is no longer a portal.
                let (entry_block, entry_state) = current_level.get_block_and_state_id(&entry_pos);
                let source_portal_axis = if entry_block == &Block::NETHER_PORTAL {
                    NetherPortalLikeProperties::from_state_id(entry_state).axis
                } else {
                    HorizontalAxis::X
                };

                let mut exit_portal =
                    NetherPortal::search_for_portal(&dest_world, approximate_exit_pos).await;
                // A spectator only goes through to a portal that already exists.
                if exit_portal.is_none() && !caller.is_spectator() {
                    // Vanilla searches and creates in one go. Here another traveller may have
                    // created the portal since the search above.
                    let _creating = dest_world.portal_creation_lock.lock().await;
                    exit_portal =
                        NetherPortal::search_for_portal(&dest_world, approximate_exit_pos).await;
                    if exit_portal.is_none() {
                        exit_portal = NetherPortal::create_exit_portal(
                            &dest_world,
                            approximate_exit_pos,
                            source_portal_axis,
                        )
                        .await;
                        if exit_portal.is_none() {
                            tracing::error!(
                                "Unable to create a portal, likely target out of worldborder"
                            );
                        }
                    }
                }
                let exit_portal = exit_portal?;

                let relative_offset = source_portal.map_or_else(
                    || Vector3::new(0.5, 0.0, 0.0),
                    |source| {
                        let source_result = PortalSearchResult {
                            lower_corner: source.lower_corner,
                            axis: source.axis,
                            width: source.width,
                            height: source.height,
                        };
                        source_result.entity_pos_in_portal(pos, &dimensions)
                    },
                );
                let target_pos = exit_portal.calculate_exit_position(relative_offset, &dimensions);
                let position = exit_portal.find_open_position(&dest_world, target_pos, &dimensions);
                let yaw = exit_portal.teleport_yaw_turn(source_portal_axis);

                Some(TeleportTransition {
                    new_world: dest_world,
                    position,
                    yaw: Some(yaw),
                    pitch: None,
                    relative_rotation: true,
                    missing_respawn_block: false,
                })
            }
        }
    }
}

pub struct TeleportTransition {
    pub new_world: Arc<World>,
    pub position: Vector3<f64>,
    pub yaw: Option<f32>,
    pub pitch: Option<f32>,
    /// Vanilla `Relative.ROTATION`: `yaw` and `pitch` turn the rotation the entity has at teleport.
    pub relative_rotation: bool,
    pub missing_respawn_block: bool,
}

impl TeleportTransition {
    pub(crate) const fn absolute(
        new_world: Arc<World>,
        position: Vector3<f64>,
        yaw: Option<f32>,
        pitch: Option<f32>,
    ) -> Self {
        Self {
            new_world,
            position,
            yaw,
            pitch,
            relative_rotation: false,
            missing_respawn_block: false,
        }
    }
}

pub struct PortalProcessor {
    pub portal_type: PortalType,
    pub entry_position: BlockPos,
    pub portal_time: u32,
    pub inside_portal_this_tick: bool,
    pub destination_world: Arc<World>,
    pub source_portal: Option<SourcePortalInfo>,
    /// The running exit lookup of an End gateway. Each lookup owns its own allocation.
    pub(crate) gateway_request: Option<Arc<()>>,
}

impl PortalProcessor {
    pub const fn new(
        portal_type: PortalType,
        entry_position: BlockPos,
        destination_world: Arc<World>,
    ) -> Self {
        Self {
            portal_type,
            entry_position,
            portal_time: 0,
            inside_portal_this_tick: true,
            destination_world,
            source_portal: None,
            gateway_request: None,
        }
    }

    pub const fn set_source_portal(&mut self, info: SourcePortalInfo) {
        self.source_portal = Some(info);
    }

    pub fn process_portal_teleportation(
        &mut self,
        current_world: &World,
        entity: &dyn crate::entity::EntityBase,
        allowed_to_teleport: bool,
    ) -> bool {
        if self.inside_portal_this_tick {
            self.inside_portal_this_tick = false;
            if allowed_to_teleport {
                self.portal_time += 1;
                let transition_time = self
                    .portal_type
                    .get_portal_transition_time(current_world, entity);
                self.portal_time >= transition_time
            } else {
                false
            }
        } else {
            self.decay_tick();
            false
        }
    }

    pub const fn decay_tick(&mut self) {
        self.portal_time = self.portal_time.saturating_sub(4);
    }

    #[must_use]
    pub const fn has_expired(&self) -> bool {
        self.portal_time == 0
    }
}
