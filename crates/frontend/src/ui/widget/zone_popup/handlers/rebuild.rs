use super::*;

#[derive(Component, PartialEq)]
struct RenderedZoneCard {
    viewer: lianyin_share::EndpointId,
    locale: String,
    data: ZoneItemData,
}

impl RenderedZoneCard {
    fn same_structure(&self, next: &Self) -> bool {
        self.viewer == next.viewer && self.locale == next.locale && self.data.zone_id == next.data.zone_id
    }
}

// Reuse the existing field consumers, including input preview and merged state.
// Retention must not turn a real runtime update into a no-op.
fn patch_retained_zone_card(
    world: &mut World,
    viewer: lianyin_share::EndpointId,
    item: &ZoneItemData,
    i18n: &crate::i18n::I18n,
) {
    let zone = &item.zone_id;
    let fallback = PlaybackFallbackText {
        title: i18n.t("app-name"),
        artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
    };
    let observed = world.get_resource::<PlayerStateCache>().and_then(|cache| {
        crate::ui::playback_projection::zone_summary_reader::read_zone_target_summary(
            cache,
            &lianyin_share::structs::zone_control::ZoneTarget {
                host_endpoint_id: viewer,
                zone_id: zone.clone(),
            },
        )
        .snapshot
        .cloned()
    });
    let cached = observed
        .as_ref()
        .map(|snapshot| {
            let mut player = snapshot.player.clone();
            player.playback_state = Some(snapshot.playback_intent);
            std::sync::Arc::new(player)
        })
        .or_else(|| super::replay::current_zone_projection_snapshot(world, zone))
        .or_else(|| {
            world
                .get_resource::<PlayerStateCache>()
                .and_then(|cache| cache.states_by_zone.get(zone).cloned())
                .map(std::sync::Arc::new)
        });
    if let Some(state) = cached.as_ref() {
        apply_zone_popup_player_state(world, state, &fallback, observed.is_some());
    } else {
        sync_zone_popup_metadata_snapshot(
            world,
            zone,
            item.current_track_title.as_deref(),
            item.current_track_artist.as_deref(),
            None,
            &fallback,
        );
    }
    if observed.is_none() {
        fail_close_zone_popup_detail_if_summary_not_ready(world, zone, &fallback);
    }
    super::metadata::set_zone_popup_text::<ZonePopupZoneName>(world, zone, &item.name);
    let cached_transport = world
        .get_resource::<PlayerStateCache>()
        .is_some_and(|cache| !matches!(read_zone_transport(cache, zone), ZoneTransportReadState::Missing));
    if let Some(snapshot) = &observed {
        super::metadata::sync_zone_popup_transport(
            world,
            zone,
            snapshot.playback_intent,
            snapshot.player.playback_control,
        );
    } else if cached_transport {
        sync_zone_popup_transport_from_cache(world, zone);
    } else {
        super::metadata::sync_zone_popup_transport(world, zone, item.playback_state, item.playback_control);
    }
    let preview = world
        .get_resource::<ZoneVolumeRequests>()
        .and_then(|requests| requests.local_preview(zone));
    let cached_volume = world
        .get_resource::<PlayerStateCache>()
        .filter(|cache| cache.authority_zone_id() == Some(zone.as_str()) || cache.zone_summary_projection_ready(zone))
        .and_then(|_| cached.as_ref().and_then(|state| state.volume));
    let volume = preview.unwrap_or_else(|| {
        crate::ui::volume::gain_to_percent(
            observed
                .as_ref()
                .and_then(|snapshot| snapshot.player.volume)
                .or(cached_volume)
                .unwrap_or(item.volume),
        )
    });
    super::metadata::set_zone_popup_slider::<ZonePopupVolumeSlider>(world, zone, volume);
    super::metadata::set_zone_popup_text::<ZonePopupVolumeText>(world, zone, &format!("{}", volume.round() as u8));
    let disabled = zone_popup_controls_disabled(item.can_accept_controls, item.is_available);
    set_zone_popup_component_disabled::<ZoneHeaderSwitchArea>(
        world,
        zone,
        zone_popup_selection_disabled(item.can_select_zone),
    );
    set_zone_popup_component_disabled::<ZoneHeaderSecondaryControls>(world, zone, false);
    set_zone_popup_component_disabled::<ZonePopupTransportControls>(world, zone, disabled);
    set_zone_popup_component_disabled::<ZonePopupActionButton>(world, zone, disabled);
    set_zone_popup_component_disabled::<ZonePopupVolumeSlider>(world, zone, disabled);
    set_zone_popup_component_disabled::<ZonePopupProgressSlider>(world, zone, disabled);
    let configured = HashMap::from([(zone.clone(), item.device_ids.clone())]);
    rebuild_zone_popup_device_sections(viewer, world, i18n, Some(zone), Some(&configured));
}

pub(crate) fn rebuild_zone_list_entity(
    viewer: lianyin_share::EndpointId,
    world: &mut World,
    list_entity: Option<Entity>,
    zones: &[ZoneInfo],
    current_zone_id: &str,
    expanded_zone_id: Option<&str>,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    i18n: &crate::i18n::I18n,
) {
    let Some(list_entity) = list_entity else {
        return;
    };
    let zone_interaction_flags = world
        .get_resource::<PlayerStateCache>()
        .map(|cache| {
            zones
                .iter()
                .map(|zone| (zone.id.clone(), zone_popup_item_interaction_flags(cache, &zone.id)))
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let zone_summaries = world
        .get_resource::<PlayerStateCache>()
        .map(|cache| {
            let current_projection_state =
                world
                    .get_resource::<CurrentZonePlaybackProjection>()
                    .and_then(|projection| {
                        (CurrentPlaybackContextReader::local_zone_id(projection, cache) == Some(current_zone_id))
                            .then(|| CurrentPlaybackContextReader::current_zone_snapshot_shared(projection))
                            .flatten()
                    });
            zones
                .iter()
                .filter_map(|zone| {
                    let is_current = zone.id == current_zone_id;
                    let summary = if is_current {
                        current_projection_state
                            .as_ref()
                            .map(|state| read_current_zone_item_summary_from_projection(state, cache, zone))?
                    } else {
                        read_zone_summary(cache, zone)
                    };
                    Some((zone.id.clone(), summary))
                })
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    if world.get_entity(list_entity).is_err() {
        return;
    }
    let previous = world
        .get::<Children>(list_entity)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut existing = previous
        .iter()
        .filter_map(|entity| {
            world
                .get::<RenderedZoneCard>(*entity)
                .map(|card| (card.data.zone_id.clone(), *entity))
        })
        .collect::<HashMap<_, _>>();
    let mut ordered = Vec::with_capacity(zones.len());
    let locale = i18n.t("settings-audio-source-local");
    for zone in zones {
        let summary = zone_summaries.get(&zone.id).cloned();
        let interaction = zone_interaction_flags
            .get(&zone.id)
            .copied()
            .unwrap_or(ZonePopupInteractionState {
                can_select_zone: true,
                can_accept_controls: false,
                is_available: true,
            });
        let mut item = ZoneItemData {
            zone_id: zone.id.clone(),
            name: zone.name.clone(),
            playback_state: summary
                .as_ref()
                .map(|summary| summary.playback_state)
                .unwrap_or(zone.playback_state),
            playback_control: summary.as_ref().and_then(|summary| summary.playback_control),
            // A limited playback summary has a zero placeholder. The explicit
            // Zone read still supplies its real volume; eligibility stays separate.
            volume: summary
                .as_ref()
                .filter(|summary| {
                    summary.kernel.render_state
                        == crate::ui::playback_projection::zone_summary_reader::ZoneSummaryRenderState::Ready
                })
                .map_or(zone.volume, |summary| summary.volume),
            can_select_zone: interaction.can_select_zone,
            can_accept_controls: interaction.can_accept_controls,
            is_available: interaction.is_available,
            is_authority_current: zone.id == current_zone_id,
            is_expanded: zone.id == current_zone_id || expanded_zone_id == Some(zone.id.as_str()),
            current_track_title: summary.as_ref().and_then(|summary| summary.current_track_title.clone()),
            current_track_artist: summary
                .as_ref()
                .and_then(|summary| summary.current_track_artist.clone()),
            device_ids: zone.devices.clone(),
            sync_snapshot: summary.and_then(|summary| summary.sync_snapshot),
        };
        if let Some(owner) = world.get::<super::super::native::ZoneListOwner>(list_entity)
            && let Some(state) = world.get::<super::super::native::NativeExtraExpansion>(owner.0)
        {
            item.is_expanded = item.is_authority_current
                || state
                    .0
                    .as_ref()
                    .is_some_and(|target| target.host_endpoint_id == viewer && target.zone_id == item.zone_id);
        }
        adopt_observed_item(world, viewer, &mut item);
        let key = RenderedZoneCard {
            viewer,
            locale: locale.clone(),
            data: item.clone(),
        };
        let entity = match existing.remove(&zone.id) {
            Some(entity)
                if world
                    .get::<RenderedZoneCard>(entity)
                    .is_some_and(|current| current.same_structure(&key)) =>
            {
                if world.get::<RenderedZoneCard>(entity) != Some(&key) {
                    world.entity_mut(entity).insert(key);
                }
                entity
            }
            previous => {
                if let Some(entity) = previous {
                    super::super::surface::retire_subtree(world, entity);
                }
                match world.spawn_scene(super::super::native::local(
                    viewer,
                    item.clone(),
                    icons.clone(),
                    i18n.clone(),
                )) {
                    Ok(mut entity) => {
                        entity.insert(key);
                        entity.id()
                    }
                    Err(error) => {
                        error!(?error, "could not mount Zone card");
                        continue;
                    }
                }
            }
        };
        super::super::native::sync_local_expanded(world, entity, viewer, &item, icons, i18n);
        let target = lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id: viewer,
            zone_id: item.zone_id.clone(),
        };
        if world
            .get::<crate::ui::zone_view_interests::ZoneViewTarget>(entity)
            .is_none_or(|marker| marker.0 != target)
        {
            world
                .entity_mut(entity)
                .insert(crate::ui::zone_view_interests::ZoneViewTarget(target));
        }
        patch_retained_zone_card(world, viewer, &item, i18n);
        ordered.push(entity);
    }
    if previous != ordered {
        let retained: std::collections::HashSet<_> = ordered.iter().copied().collect();
        for entity in previous.into_iter().filter(|entity| !retained.contains(entity)) {
            if world.get_entity(entity).is_ok() {
                super::super::surface::retire_subtree(world, entity);
            }
        }
        world.entity_mut(list_entity).replace_children(&ordered);
    }
}

/// Authority changes can select an already expanded card without another read.
/// Reuse each mounted card's configuration and derive runtime facts from cache.
pub(crate) fn sync_native_authority(world: &mut World) {
    let Some(i18n) = world.get_resource::<crate::i18n::I18n>().cloned() else {
        return;
    };
    let Some(icons) = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.clone()) else {
        return;
    };
    let cards = world
        .query_filtered::<(Entity, &RenderedZoneCard, &ChildOf), With<super::super::native::NativeZonePresentation>>()
        .iter(world)
        .map(|(entity, card, parent)| (entity, card.viewer, card.data.clone(), parent.parent()))
        .collect::<Vec<_>>();
    for (entity, viewer, mut item, list) in cards {
        let Some(owner) = world
            .get::<super::super::native::ZoneListOwner>(list)
            .map(|owner| owner.0)
        else {
            continue;
        };
        if world.get::<Visibility>(owner) == Some(&Visibility::Hidden) {
            continue;
        }
        let extra = world
            .get::<super::super::native::NativeExtraExpansion>(owner)
            .and_then(|state| state.0.as_ref());
        let Some(cache) = world.get_resource::<PlayerStateCache>() else {
            continue;
        };
        item.is_authority_current = cache
            .effective_current_target()
            .is_some_and(|target| target.host_endpoint_id == viewer && target.zone_id == item.zone_id);
        item.is_expanded = item.is_authority_current
            || extra.is_some_and(|target| target.host_endpoint_id == viewer && target.zone_id == item.zone_id);
        let summary_ready = cache.zone_summary_projection_ready(&item.zone_id);
        if item.is_authority_current || summary_ready {
            if let Some(state) = cache.states_by_zone.get(&item.zone_id) {
                item.volume = state.volume.unwrap_or(item.volume);
                item.current_track_title = state.title.clone();
                item.current_track_artist = state.artist.clone();
            }
            item.sync_snapshot = cache.zone_sync_snapshot(&item.zone_id).cloned();
        } else {
            item.current_track_title = None;
            item.current_track_artist = None;
            item.sync_snapshot = None;
        }
        let interaction = zone_popup_item_interaction_flags(cache, &item.zone_id);
        item.can_select_zone = interaction.can_select_zone;
        item.can_accept_controls = interaction.can_accept_controls;
        item.is_available = interaction.is_available;
        match read_zone_transport(cache, &item.zone_id) {
            ZoneTransportReadState::Trusted(state) => {
                item.playback_state = state;
                item.playback_control = cache
                    .states_by_zone
                    .get(&item.zone_id)
                    .and_then(|state| state.playback_control);
            }
            ZoneTransportReadState::FailClosed => {
                item.playback_state = PlaybackState::Error;
                item.playback_control = None;
            }
            ZoneTransportReadState::Missing => {}
        }
        adopt_observed_item(world, viewer, &mut item);
        super::super::native::sync_local_expanded(world, entity, viewer, &item, &icons, &i18n);
        patch_retained_zone_card(world, viewer, &item, &i18n);
        if let Some(mut card) = world.get_mut::<RenderedZoneCard>(entity)
            && card.data != item
        {
            card.data = item;
        }
    }
}

pub(crate) fn rebuild_zone_popup_device_sections(
    viewer: lianyin_share::EndpointId,
    world: &mut World,
    i18n: &crate::i18n::I18n,
    target_zone_id: Option<&str>,
    configured_device_ids_by_zone: Option<&HashMap<String, Vec<String>>>,
) {
    let sections = {
        let mut q =
            world.query_filtered::<(Entity, &UiZoneId, &ZonePopupConfiguredDeviceIds), With<ZonePopupDevicesSection>>();
        q.iter(world)
            .filter(|(_, zone_id, _)| target_zone_id.is_none_or(|target| zone_id.0 == target))
            .map(|(entity, zone_id, configured)| (entity, zone_id.0.clone(), configured.0.clone()))
            .collect::<Vec<_>>()
    };

    for (entity, zone_id, cached_configured_device_ids) in sections {
        let sync_snapshot = world.get_resource::<PlayerStateCache>().and_then(|cache| {
            crate::ui::playback_projection::zone_summary_reader::read_zone_target_summary(
                cache,
                &lianyin_share::structs::zone_control::ZoneTarget {
                    host_endpoint_id: viewer,
                    zone_id: zone_id.clone(),
                },
            )
            .snapshot
            .map(|snapshot| snapshot.sync.clone())
            .or_else(|| {
                (cache.authority_zone_id() == Some(zone_id.as_str()) || cache.zone_summary_projection_ready(&zone_id))
                    .then(|| cache.zone_sync_snapshot(&zone_id).cloned())
                    .flatten()
            })
        });
        let configured_device_ids = configured_device_ids_by_zone
            .and_then(|by_zone| by_zone.get(&zone_id).cloned())
            .unwrap_or_else(|| cached_configured_device_ids.clone());
        let label = world
            .get::<Children>(entity)
            .and_then(|children| children.first())
            .and_then(|button| {
                world.get::<Children>(*button).and_then(|children| {
                    children
                        .iter()
                        .find(|child| world.get::<ZonePopupDeviceSummary>(*child).is_some())
                })
            });
        if let Some(label) = label {
            let summary = zone_device_summary(&configured_device_ids, sync_snapshot.as_ref(), i18n);
            if let Some(mut text) = world.get_mut::<Text>(label)
                && text.0 != summary
            {
                text.0 = summary;
            }
        }
        if cached_configured_device_ids != configured_device_ids {
            world
                .entity_mut(entity)
                .insert(ZonePopupConfiguredDeviceIds(configured_device_ids));
        }
    }
}

pub(crate) fn build_zone_configured_device_map(zones: &[ZoneInfo]) -> HashMap<String, Vec<String>> {
    zones
        .iter()
        .map(|zone| (zone.id.clone(), zone.devices.clone()))
        .collect()
}

pub(crate) fn sanitize_expanded_zone(zones: &[ZoneInfo], popup_ui_state: &mut ZonePopupUiState) -> Option<String> {
    let expanded_zone_id = sanitize_expanded_zone_id(zones, popup_ui_state.expanded_zone_id.clone());
    popup_ui_state.expanded_zone_id = expanded_zone_id.clone();
    expanded_zone_id
}

pub(crate) fn sanitize_expanded_zone_id(zones: &[ZoneInfo], expanded_zone_id: Option<String>) -> Option<String> {
    expanded_zone_id.filter(|zone_id| zones.iter().any(|zone| zone.id == *zone_id))
}

fn adopt_observed_item(world: &World, viewer: lianyin_share::EndpointId, item: &mut ZoneItemData) {
    let Some(cache) = world.get_resource::<PlayerStateCache>() else {
        return;
    };
    let target = lianyin_share::structs::zone_control::ZoneTarget {
        host_endpoint_id: viewer,
        zone_id: item.zone_id.clone(),
    };
    let read = crate::ui::playback_projection::zone_summary_reader::read_zone_target_summary(cache, &target);
    if let Some(snapshot) = read.snapshot {
        item.playback_state = snapshot.playback_intent;
        item.playback_control = snapshot.player.playback_control;
        item.volume = snapshot.player.volume.unwrap_or(item.volume);
        item.current_track_title = snapshot.player.title.clone();
        item.current_track_artist = snapshot.player.artist.clone();
        item.sync_snapshot = Some(snapshot.sync.clone());
        let interaction = zone_popup_item_interaction_flags(cache, &item.zone_id);
        item.can_accept_controls = interaction.can_accept_controls;
        item.is_available = interaction.is_available;
    } else if !item.is_authority_current {
        item.can_accept_controls = false;
        item.is_available = !matches!(
            read.state,
            crate::ui::playback_projection::zone_summary_reader::ZoneTargetReadState::Unavailable(_)
        );
    }
}

pub(super) fn patch_observed_local_cards(world: &mut World, target: &lianyin_share::structs::zone_control::ZoneTarget) {
    let Some(i18n) = world.get_resource::<crate::i18n::I18n>().cloned() else {
        return;
    };
    let cards = world
        .query::<(Entity, &RenderedZoneCard)>()
        .iter(world)
        .filter(|(entity, card)| {
            card.viewer == target.host_endpoint_id
                && card.data.zone_id == target.zone_id
                && super::super::surface::shown(world, *entity)
        })
        .map(|(entity, card)| (entity, card.viewer, card.data.clone()))
        .collect::<Vec<_>>();
    for (entity, viewer, mut item) in cards {
        adopt_observed_item(world, viewer, &mut item);
        super::super::native::cancel_invalid_local_seek(world, entity, target);
        patch_retained_zone_card(world, viewer, &item, &i18n);
        if let Some(mut card) = world.get_mut::<RenderedZoneCard>(entity)
            && card.data != item
        {
            card.data = item;
        }
    }
}
