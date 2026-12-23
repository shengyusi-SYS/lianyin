use super::*;

pub(crate) fn schedule_zone_popup_rebuild(
    commands: &mut Commands,
    lists: Vec<Entity>,
    zones: Vec<ZoneInfo>,
    current_zone_id: String,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    commands.queue(move |world: &mut World| {
        let revision = world
            .get_resource::<super::ZonePopupRoster>()
            .map(|roster| roster.revision);
        let bindings = lists
            .iter()
            .filter_map(|list| {
                world.get::<super::super::native::ZoneListOwner>(*list).map(|owner| {
                    (
                        *list,
                        owner.0,
                        world
                            .get::<super::super::surface::SurfaceReadGeneration>(owner.0)
                            .map(|generation| generation.0),
                    )
                })
            })
            .collect::<Vec<_>>();
        world.trigger(AsyncTask::spawn(async move |ivk| {
            let mut cq = CommandQueue::default();
            let viewer = ivk.get_local_identity().await?.public_key.parse()?;
            let mut zone_sync_snapshots = Vec::new();
            for zone in &zones {
                if let Ok(snapshot) = ivk
                    .get_zone_sync_snapshot(GetZoneSyncSnapshotInvoke {
                        zone_id: zone.id.clone(),
                    })
                    .await
                {
                    zone_sync_snapshots.push(snapshot);
                }
            }

            cq.push(move |world: &mut World| {
                if revision
                    != world
                        .get_resource::<super::ZonePopupRoster>()
                        .map(|roster| roster.revision)
                {
                    return;
                }
                {
                    let mut cache = world.resource_mut::<PlayerStateCache>();
                    for snapshot in &zone_sync_snapshots {
                        cache.apply_zone_sync_snapshot(snapshot);
                    }
                }
                // Authority may have changed while identity/sync reads were in flight.
                // In particular, equal local/remote Zone IDs are different Targets.
                let current_zone_id = world
                    .get_resource::<PlayerStateCache>()
                    .filter(|cache| cache.control_authority_snapshot.is_some())
                    .map(|cache| cache.authority_zone_id().unwrap_or_default().to_owned())
                    .unwrap_or(current_zone_id);
                // Expansion is current UI intent, not part of the captured backend request.
                let expanded_zone_id = sanitize_expanded_zone(&zones, &mut world.resource_mut::<ZonePopupUiState>());
                let fallback = PlaybackFallbackText {
                    title: i18n.t("app-name"),
                    artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
                };
                let native_mounted = lists
                    .iter()
                    .any(|list| world.get::<super::super::native::NativeLocalList>(*list).is_some());
                let mounted_lists = super::super::native::local_lists(world);
                for list in lists {
                    let rebound =
                        bindings
                            .iter()
                            .find(|(target, _, _)| *target == list)
                            .is_some_and(|(_, owner, generation)| {
                                world
                                    .get::<super::super::native::ZoneListOwner>(list)
                                    .is_none_or(|now| now.0 != *owner)
                                    || world
                                        .get::<super::super::surface::SurfaceReadGeneration>(*owner)
                                        .map(|now| now.0)
                                        != *generation
                            });
                    if rebound || !mounted_lists.contains(&list) {
                        continue;
                    }
                    rebuild_zone_list_entity(
                        viewer,
                        world,
                        Some(list),
                        &zones,
                        &current_zone_id,
                        expanded_zone_id.as_deref(),
                        &icons,
                        &i18n,
                    );
                }
                if native_mounted {
                    replay_cached_zone_popup_states(world, &zones, &current_zone_id, &fallback);
                    replay_expanded_zone_popup_state(world, expanded_zone_id.as_deref(), &fallback);
                }
            });
            Ok(cq)
        }));
    });
}

pub(crate) fn reset_zone_popup_detail_state(world: &mut World, zone_id: &str, fallback: &PlaybackFallbackText) {
    if world.get_resource::<PlayerStateCache>().is_some_and(|cache| {
        cache
            .control_authority_snapshot
            .as_ref()
            .and_then(|authority| authority.local_endpoint_id)
            .is_some_and(|viewer| {
                crate::ui::playback_projection::zone_summary_reader::read_zone_target_summary(
                    cache,
                    &lianyin_share::structs::zone_control::ZoneTarget {
                        host_endpoint_id: viewer,
                        zone_id: zone_id.to_owned(),
                    },
                )
                .snapshot
                .is_some()
            })
    }) {
        return;
    }
    sync_zone_popup_metadata_snapshot(world, zone_id, None, None, None, fallback);
    set_progress_row_display(world, zone_id, Visibility::Hidden);
}

pub(crate) fn fail_close_zone_popup_detail_if_summary_not_ready(
    world: &mut World,
    zone_id: &str,
    fallback: &PlaybackFallbackText,
) {
    let observed = world.get_resource::<PlayerStateCache>().is_some_and(|cache| {
        cache
            .control_authority_snapshot
            .as_ref()
            .and_then(|authority| authority.local_endpoint_id)
            .is_some_and(|viewer| {
                crate::ui::playback_projection::zone_summary_reader::read_zone_target_summary(
                    cache,
                    &lianyin_share::structs::zone_control::ZoneTarget {
                        host_endpoint_id: viewer,
                        zone_id: zone_id.to_owned(),
                    },
                )
                .snapshot
                .is_some()
            })
    });
    if observed {
        return;
    }
    let should_fail_close = world
        .get_resource::<PlayerStateCache>()
        .map(|cache| cache.authority_zone_id() != Some(zone_id) && !cache.zone_summary_projection_ready(zone_id))
        .unwrap_or(false);
    if !should_fail_close {
        return;
    }

    reset_zone_popup_detail_state(world, zone_id, fallback);
    sync_zone_popup_transport_from_cache(world, zone_id);
}
