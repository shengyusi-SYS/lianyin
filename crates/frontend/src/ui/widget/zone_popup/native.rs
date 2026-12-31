//! Native presentation of the existing Zone quick controls. All markers below
//! are consumed by the same projection, command and membership observers.
use super::build::{ZonePopupActionButton, ZonePopupNavigationButton};
use super::surface::{SurfaceReadGeneration, cancel_input, retire_subtree, shown};
use super::*;
use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::SvgIconsArc},
    ui::widget::{control_bar::UiZoneId, playback_cover::PlaybackCoverPlaceholder},
};
use bevy::{ecs::world::CommandQueue, picking::hover::Hovered, ui::InteractionDisabled, ui_widgets::ValueChange};
use bevy_flair::prelude::*;
use lianyin_share::{
    EndpointId,
    structs::{
        invoke::{InvokeSenderTrait, SetCurrentZoneInvoke},
        zone_control::{ZoneSharedSnapshot, ZoneTarget},
    },
};
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ButtonKind, SliderOptions},
};

/// Native skin is selected at construction, never applied over legacy tokens.
#[derive(Component, Clone, Default)]
pub(crate) struct NativeZonePresentation;
/// Explicit lifetime owner for a Native list, independent of responsive parents.
#[derive(Component)]
pub(crate) struct ZoneListOwner(pub Entity);
#[derive(Component)]
pub(crate) struct NativeLocalList;
/// One optional extra card is a surface-local viewing choice, alongside the
/// independently selected control target. It has no observation authority.
#[derive(Component, Default)]
pub(crate) struct NativeExtraExpansion(pub Option<ZoneTarget>);
/// Actual expanded content demand. The publisher decides how the current
/// protocol represents it; cards never own observation scope or authority.
#[derive(Component, Clone)]
pub(crate) struct NativeExpandedTarget {
    pub owner: Entity,
    pub target: ZoneTarget,
}

pub(super) fn install(app: &mut App) {
    app.add_observer(initialize_volume)
        .add_observer(commit_progress)
        .add_observer(end_progress)
        .add_observer(authority);
}
pub(super) fn local_lists(world: &mut World) -> Vec<Entity> {
    world
        .query_filtered::<(Entity, Option<&ZoneListOwner>), With<NativeLocalList>>()
        .iter(world)
        .filter(|(list, owner)| shown(world, owner.map_or(*list, |owner| owner.0)))
        .map(|(entity, _)| entity)
        .collect()
}
pub(crate) fn mount(world: &mut World, owner: Entity, body: Entity) {
    let i18n = world.resource::<I18n>().clone();
    let scroll = world
        .spawn((
            Node::default(),
            ClassList::new("zone-panel-scroll"),
            ui_widget::EnhancedScroll,
            ChildOf(body),
        ))
        .id();
    world.spawn((
        Text::new(i18n.t("zone-quick-local")),
        Node::default(),
        ClassList::new("zone-section-label"),
        ChildOf(scroll),
    ));
    world.spawn((
        Node::default(),
        ZoneListOwner(owner),
        NativeLocalList,
        NativeZonePresentation,
        ClassList::new("zone-quick-list"),
        ChildOf(scroll),
    ));
    world.spawn((
        Text::new(i18n.t("zone-quick-joined")),
        Node::default(),
        ClassList::new("zone-section-label"),
        ChildOf(scroll),
    ));
    world.spawn((
        crate::ui::widget::zone_members::section(),
        NativeZonePresentation,
        ZoneListOwner(owner),
        ClassList::new("zone-quick-list"),
        ChildOf(scroll),
    ));
    refresh(world, owner);
}

pub(crate) fn refresh(world: &mut World, owner: Entity) {
    if !shown(world, owner) {
        return;
    }
    let generation = if let Some(mut generation) = world.get_mut::<SurfaceReadGeneration>(owner) {
        generation.0 += 1;
        generation.0
    } else {
        world.entity_mut(owner).insert(SurfaceReadGeneration(1));
        1
    };
    world.trigger(crate::ui::widget::zone_members::RefreshZoneClientMembers);
    if let Some(zones) = world
        .get_resource::<handlers::ZonePopupRoster>()
        .filter(|roster| roster.revision > 0)
        .map(|roster| roster.zones.clone())
    {
        handlers::replay_surface(world, owner, &zones);
        return;
    }
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let zones = ivk.get_all_zones().await?;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if shown(world, owner)
                && world
                    .get::<SurfaceReadGeneration>(owner)
                    .is_some_and(|current| current.0 == generation)
                && world
                    .get_resource::<handlers::ZonePopupRoster>()
                    .is_none_or(|roster| roster.revision == 0)
            {
                world.trigger(crate::ui::ui_event::ZoneListChanged { zones });
            }
        });
        Ok(queue)
    }));
}

fn initialize_volume(
    event: On<Add<ZonePopupVolumeSlider>>,
    sliders: Query<&UiZoneId, With<NativeZonePresentation>>,
    requests: Option<Res<crate::ui::widget::zone_volume::ZoneVolumeRequests>>,
    mut commands: Commands,
) {
    if let Ok(zone) = sliders.get(event.entity)
        && let Some(value) = requests.as_ref().and_then(|requests| requests.local_preview(&zone.0))
    {
        commands
            .entity(event.entity)
            .insert(bevy::ui_widgets::SliderValue(value));
    }
}
fn disabled_scene(disabled: bool) -> Option<impl Scene> {
    disabled.then(|| bsn! { InteractionDisabled })
}
fn zone_icon(icon: bevy_resvg::prelude::UiSvg) -> impl Scene {
    bsn! { @ds::svg_icon(icon) ClassList::new("icon") }
}
fn icon_button(icon: bevy_resvg::prelude::UiSvg, label: String) -> impl Scene {
    bsn! { @ds::icon_button(label, bsn_list!{@zone_icon(icon)}, ButtonKind::Ghost) }
}
fn volume_number(value: String) -> impl Scene {
    bsn! {
        Text(value) TextLayout::no_wrap() ClassList::new("zone-volume-number")
        Children [TextSpan::new("%")]
    }
}
pub(super) fn sync_expand_icon(world: &mut World, button: Entity, expanded: bool, icons: &SvgIconsArc) {
    let icon = world.get::<Children>(button).and_then(|children| {
        children
            .iter()
            .find(|child| world.get::<bevy_resvg::prelude::UiSvg>(*child).is_some())
    });
    if let Some(icon) = icon {
        let next = if expanded {
            icons.chevron_up()
        } else {
            icons.chevron_down()
        };
        if let Some(mut current) = world.get_mut::<bevy_resvg::prelude::UiSvg>(icon)
            && current.0 != next.0
        {
            *current = next;
        }
    }
}
fn zone_binding(zone: String) -> impl Scene {
    bsn! { ~{UiZoneId(zone)} }
}
fn slider(value: f32, label: String) -> impl Scene {
    bsn! { @ds::slider_with_options(value, 0.0, 100.0, SliderOptions { label, step: 1.0, precision: 0 }) NativeZonePresentation }
}
fn choose(target: ZoneTarget) -> impl Fn(On<TapActivate>, Commands) + Clone {
    move |_: On<TapActivate>, mut commands: Commands| select_control_target(&mut commands, target.clone())
}

pub(crate) fn select_control_target(commands: &mut Commands, target: ZoneTarget) {
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.set_current_zone(SetCurrentZoneInvoke { target }).await;
        let mut queue = CommandQueue::default();
        if let Err(error) = result {
            let key = crate::ui::widget::zone_members::zone_access_warning_key(&error)
                .unwrap_or("zone-clients-select-failed");
            queue.push(move |world: &mut World| {
                world.trigger(crate::ui::ui_event::WarningEvent {
                    i18n_key: key.into(),
                    args: Default::default(),
                })
            });
        }
        Ok(queue)
    }));
}
fn expand_local(target: ZoneTarget) -> impl Fn(On<TapActivate>, Commands) + Clone {
    move |event: On<TapActivate>, mut commands: Commands| {
        let target = target.clone();
        let source = event.entity;
        commands.queue(move |world: &mut World| toggle_extra(world, source, target));
    }
}
pub(super) fn toggle_extra(world: &mut World, source: Entity, target: ZoneTarget) {
    let Some(surface) = std::iter::successors(Some(source), |entity| {
        world.get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .find(|entity| world.get::<NativeZoneSurface>(*entity).is_some()) else {
        return;
    };
    let next = world
        .get::<NativeExtraExpansion>(surface)
        .and_then(|state| (state.0.as_ref() != Some(&target)).then_some(target.clone()));
    world.entity_mut(surface).insert(NativeExtraExpansion(next.clone()));
    let local = world
        .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
        .and_then(|cache| cache.control_authority_snapshot.as_ref())
        .and_then(|snapshot| snapshot.local_endpoint_id);
    let cards = world
        .query_filtered::<(Entity, &RemoteQuickCard), With<NativeZonePresentation>>()
        .iter(world)
        .filter(|(entity, _)| {
            std::iter::successors(Some(*entity), |entity| {
                world.get::<ChildOf>(*entity).map(ChildOf::parent)
            })
            .any(|entity| entity == surface)
        })
        .map(|(entity, card)| (entity, card.target.clone()))
        .collect::<Vec<_>>();
    for (entity, card_target) in cards {
        let expanded = next.as_ref() == Some(&card_target);
        if let Some(mut state) = world.get_mut::<RemoteQuickExpanded>(entity)
            && state.0 != expanded
        {
            state.0 = expanded;
        }
        handlers::patch_remote_quick_card(world, entity);
    }
    if let Some(zones) = world
        .get_resource::<handlers::ZonePopupRoster>()
        .filter(|roster| roster.revision > 0)
        .map(|roster| roster.zones.clone())
    {
        // The surface owns this viewing choice. Do not change the legacy panel's
        // independent choice or read playback merely to change an expansion.
        handlers::replay_surface(world, surface, &zones);
        return;
    }
    let previous_local = world.resource::<ZonePopupUiState>().expanded_zone_id.clone();
    let next_local = next
        .filter(|target| Some(target.host_endpoint_id) == local)
        .map(|target| target.zone_id);
    if let Some(zone_id) = next_local {
        // The existing event owns reads and applies the latest viewing intent.
        if previous_local.as_deref() == Some(&zone_id) {
            world.resource_mut::<ZonePopupUiState>().expanded_zone_id = None;
        }
        world.trigger(ToggleExpand { zone_id });
    } else if let Some(zone_id) = previous_local {
        world.trigger(ToggleExpand { zone_id });
    }
}
fn details(target: ZoneTarget) -> impl Fn(On<TapActivate>, Commands) + Clone {
    move |event: On<TapActivate>, mut commands: Commands| {
        commands.trigger(crate::ui::widget::zone_members::OpenZoneMemberDetails {
            target: target.clone(),
            above: false,
            source: Some(event.entity),
        });
    }
}
pub(crate) fn local(viewer: EndpointId, data: ZoneItemData, icons: SvgIconsArc, i18n: I18n) -> impl Scene {
    let zone = data.zone_id.clone();
    let target = ZoneTarget {
        host_endpoint_id: viewer,
        zone_id: zone.clone(),
    };
    let selected = data.is_authority_current;
    let volume = crate::ui::volume::gain_to_percent(data.volume);
    let (pause, play) = build::zone_popup_play_control_displays(data.playback_state, data.playback_control);
    let waiting =
        crate::ui::playback_projection::playback_control_for_display(data.playback_control, Some(data.playback_state))
            .waiting_for_playback;
    let disabled = zone_popup_controls_disabled(data.can_accept_controls, data.is_available);
    let selection = zone_popup_selection_disabled(data.can_select_zone);
    let host = if selected {
        format!(
            "{} · {}",
            i18n.t("connection-current-region"),
            i18n.t("settings-audio-source-local")
        )
    } else {
        i18n.t("settings-audio-source-local")
    };
    let name = data.name;
    let select = choose(target);
    let pause_command = build::make_play_pause_observer(zone.clone());
    let play_command = build::make_play_pause_observer(zone.clone());
    let expand_command = expand_local(ZoneTarget {
        host_endpoint_id: viewer,
        zone_id: zone.clone(),
    });
    let view_target = crate::ui::zone_view_interests::ZoneViewTarget(ZoneTarget {
        host_endpoint_id: viewer,
        zone_id: zone.clone(),
    });
    let expand_icon = if data.is_expanded {
        icons.chevron_up()
    } else {
        icons.chevron_down()
    };
    bsn! {
        Node::default() Hovered::default() NativeZonePresentation ZonePopupItem @zone_binding(zone.clone())
        ~{view_target}
        ClassList::new(if selected { "zone-quick-card is-selected" } else { "zone-quick-card" })
        Children [
            Node::default() ZoneItemHeader @zone_binding(zone.clone()) ClassList::new("zone-quick-header") Children [
                @ds::button_with_content((), ButtonKind::Ghost) ZoneHeaderSwitchArea @zone_binding(zone.clone())
                ClassList::new("button ghost zone-quick-select") @{disabled_scene(selection)} on(select) Children [
                    @zone_icon(icons.radio())
                    -- Node::default() ClassList::new("zone-quick-identity") Children [
                        Text({name.clone()}) ZonePopupZoneName @zone_binding(zone.clone()) ClassList::new("zone-quick-name")
                        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
                        -- Text(host) ZoneQuickHostLabel @zone_binding(zone.clone()) ClassList::new("zone-quick-host")
                        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
                    ]
                ]
                -- Node::default() ClassList::new("zone-quick-actions") ZoneHeaderSecondaryControls @zone_binding(zone.clone()) Children [
                    Node::default() ZoneHeaderPlayBtnContainer @zone_binding(zone.clone()) Children [
                        @ds::svg_icon(icons.playback_loading_ring()) ZonePopupPlayWaiting @zone_binding(zone.clone())
                        ClassList::new("zone-play-waiting") ~{if waiting {Visibility::Visible} else {Visibility::Hidden}}
                        ~{ui_widget::SpinnerSpeed(std::f32::consts::TAU/1.4)} UiTransform::default()
                        @{waiting.then(||bsn! {ui_widget::Spinner})}
                        -- Node { display: pause } ~{bevy::input_focus::tab_navigation::TabNavigationDisabled(pause == Display::None)} ZoneHeaderPlayBtnPlaying @zone_binding(zone.clone()) Children [
                            @icon_button(icons.pause(), i18n.t("player-play-pause")) ZonePopupActionButton @zone_binding(zone.clone()) @{disabled_scene(disabled)}
                            ClassList::new("button ghost icon-button zone-quick-play")
                            on(pause_command)
                        ]
                        -- Node { display: play } ~{bevy::input_focus::tab_navigation::TabNavigationDisabled(play == Display::None)} ZoneHeaderPlayBtnPaused @zone_binding(zone.clone()) Children [
                            @icon_button(icons.play(), i18n.t("player-play-pause")) ZonePopupActionButton @zone_binding(zone.clone()) @{disabled_scene(disabled)}
                            ClassList::new("button ghost icon-button zone-quick-play")
                            on(play_command)
                        ]
                    ]
                    -- @icon_button(expand_icon, i18n.t("zone-title")) ZoneHeaderExpandButton @zone_binding(zone.clone())
                    ClassList::new("button ghost icon-button zone-quick-expand")
                    ~{if selected { Visibility::Hidden } else { Visibility::Visible }} on(expand_command)
                ]
                -- Node::default() ClassList::new("zone-quick-volume") Children [
                    @slider(volume, i18n.t("player-volume")) ZonePopupVolumeSlider @zone_binding(zone.clone()) @{disabled_scene(disabled)}
                    -- @volume_number((volume.round() as u8).to_string()) ZonePopupVolumeText @zone_binding(zone.clone())
                ]
            ]
        ]
    }
}
/// Retain the actual header/input entities while only the optional full body
/// follows the current Target and this surface's additional viewing choice.
pub(super) fn sync_local_expanded(
    world: &mut World,
    card: Entity,
    viewer: EndpointId,
    data: &ZoneItemData,
    icons: &SvgIconsArc,
    i18n: &I18n,
) {
    if let Some(mut classes) = world.get_mut::<ClassList>(card)
        && classes.contains("is-selected") != data.is_authority_current
    {
        if data.is_authority_current {
            classes.add("is-selected");
        } else {
            classes.remove("is-selected");
        }
    }
    let host = if data.is_authority_current {
        format!(
            "{} · {}",
            i18n.t("connection-current-region"),
            i18n.t("settings-audio-source-local")
        )
    } else {
        i18n.t("settings-audio-source-local")
    };
    let parts = world
        .query_filtered::<
            (Entity, &UiZoneId, Has<ZoneQuickHostLabel>),
            Or<(With<ZoneQuickHostLabel>, With<ZoneHeaderExpandButton>)>,
        >()
        .iter(world)
        .filter(|(entity, zone, _)| {
            zone.0 == data.zone_id
                && std::iter::successors(Some(*entity), |entity| {
                    world.get::<ChildOf>(*entity).map(ChildOf::parent)
                })
                .any(|entity| entity == card)
        })
        .map(|(entity, _, host)| (entity, host))
        .collect::<Vec<_>>();
    for (entity, is_host) in parts {
        if is_host {
            if let Some(mut text) = world.get_mut::<Text>(entity)
                && text.0 != host
            {
                text.0.clone_from(&host);
            }
        } else {
            sync_expand_icon(world, entity, data.is_expanded, icons);
            let visible = if data.is_authority_current {
                Visibility::Hidden
            } else {
                Visibility::Visible
            };
            if world.get::<Visibility>(entity) != Some(&visible) {
                world.entity_mut(entity).insert(visible);
            }
        }
    }
    let body = world.get::<Children>(card).and_then(|children| {
        children
            .iter()
            .find(|child| world.get::<ZoneExpandedSection>(*child).is_some())
    });
    if !data.is_expanded {
        if let Some(body) = body {
            retire_subtree(world, body);
        }
        return;
    }
    if let Some(body) = body {
        if let Some(mut node) = world.get_mut::<Node>(body)
            && node.display != Display::Flex
        {
            node.display = Display::Flex;
        }
        return;
    }
    match world.spawn_scene(local_expanded(viewer, data.clone(), icons.clone(), i18n.clone())) {
        Ok(mut body) => {
            body.insert(ChildOf(card));
        }
        Err(error) => error!(?error, "could not mount Native local Zone details"),
    }
}
fn quick_transfer(target: ZoneTarget, icons: &SvgIconsArc, i18n: &I18n) -> impl Scene + use<> {
    use crate::ui::widget::zone_members::transfer;
    let label = i18n.t("transfer-playback");
    bsn! {
        @ds::button_with_content((), ButtonKind::Ghost)
        ClassList::new("button ghost zone-transfer-link") ~{transfer::TransferButton::Quick(target)}
        on(transfer::open) Children [
            @zone_icon(icons.arrow_right_left())
            -- Text(label) ClassList::new("button-label") TextLayout::no_wrap()
        ]
    }
}

fn local_expanded(viewer: EndpointId, data: ZoneItemData, icons: SvgIconsArc, i18n: I18n) -> impl Scene {
    let zone = data.zone_id;
    let target = ZoneTarget {
        host_endpoint_id: viewer,
        zone_id: zone.clone(),
    };
    let fallback = crate::playback_display::PlaybackFallbackText {
        title: i18n.t("app-name"),
        artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
    };
    let title = crate::playback_display::display_title(data.current_track_title.as_deref(), &fallback);
    let artist = crate::playback_display::display_artist(data.current_track_artist.as_deref(), &fallback);
    let summary = crate::ui::playback_projection::outputs::OutputSummary::new(
        &zone,
        &data.device_ids,
        data.sync_snapshot.as_ref(),
    )
    .label(&i18n);
    let disabled = zone_popup_controls_disabled(data.can_accept_controls, data.is_available);
    let demand_target = target.clone();
    let open_details = details(target.clone());
    let previous_command = build::make_zone_popup_prev_observer(zone.clone());
    let next_command = build::make_zone_popup_next_observer(zone.clone());
    bsn! {
        #Expanded Node::default() ZoneExpandedSection @zone_binding(zone.clone()) ClassList::new("zone-quick-expanded")
        template(move |context| Ok(NativeExpandedTarget { owner:context.entity.id(), target:demand_target.clone() })) Children [
            Node::default() ClassList::new("zone-quick-track") Children [
                Node::default() ZonePopupCover @zone_binding(zone.clone()) ClassList::new("zone-quick-cover") Children [
                    @ds::svg_icon(icons.music()) PlaybackCoverPlaceholder Visibility::Visible
                ]
                -- Node::default() ClassList::new("zone-quick-copy") Children [
                    Text(title) ZonePopupSongTitle @zone_binding(zone.clone()) ClassList::new("zone-quick-title") TextLayout::no_wrap()
                    -- Text(artist) ZonePopupArtist @zone_binding(zone.clone()) ClassList::new("zone-quick-host") TextLayout::no_wrap()
                ]
                -- @icon_button(icons.skip_back(), i18n.t("player-previous")) ZonePopupNavigationButton @zone_binding(zone.clone()) @{disabled_scene(disabled)} on(previous_command)
                -- @icon_button(icons.skip_forward(), i18n.t("player-next")) ZonePopupNavigationButton @zone_binding(zone.clone()) @{disabled_scene(disabled)} on(next_command)
            ]
            -- Node::default() ZonePopupProgressRow @zone_binding(zone.clone()) ClassList::new("zone-quick-progress") Visibility::Hidden Children [
                Text::default() ZonePopupCurrentTime @zone_binding(zone.clone()) ClassList::new("zone-time")
                -- @slider(0.0, i18n.t("player-progress")) ZonePopupProgressSlider ZonePopupProgressTotalMs { total_ms: 0 } @zone_binding(zone.clone()) @{disabled_scene(disabled)}
                -- Text::default() ZonePopupTotalTime @zone_binding(zone.clone()) ClassList::new("zone-time")
            ]
            -- Node::default() ZonePopupDevicesSection @zone_binding(zone.clone()) ~{ZonePopupConfiguredDeviceIds(data.device_ids)} ClassList::new("zone-quick-outputs") Children [
                @ds::button_with_content((), ButtonKind::Ghost) ClassList::new("button ghost zone-output-link") on(open_details) Children [
                    @zone_icon(icons.speaker())
                    -- Text(summary) build::ZonePopupDeviceSummary ClassList::new("zone-quick-host")
                    -- @zone_icon(icons.chevron_right())
                ]
                -- @quick_transfer(target, &icons, &i18n)
            ]
        ]
    }
}

pub(crate) fn remote(
    viewer: EndpointId,
    target: ZoneTarget,
    membership_id: uuid::Uuid,
    name: String,
    host: String,
    snapshot: Option<std::sync::Arc<ZoneSharedSnapshot>>,
    icons: SvgIconsArc,
    i18n: I18n,
) -> impl Scene {
    let card = RemoteQuickCard {
        observation_generation: 0,
        viewer,
        target: target.clone(),
        membership_id,
        snapshot,
    };
    let label = crate::ui::widget::zone_members::ZoneTargetName {
        target: target.clone(),
        suffix: String::new(),
    };
    let view_target = crate::ui::zone_view_interests::ZoneViewTarget(target.clone());
    let source = crate::ui::source_label::SourceLabel::new(&target.host_endpoint_id.to_string(), &host);
    bsn! {
        #Owner Node::default() Hovered::default() NativeZonePresentation ClassList::new("zone-quick-card") RemoteQuickExpanded::default()
        ~{card} ~{view_target}
        Children [
            Node::default() ClassList::new("zone-quick-header") Children [
                @ds::button_with_content((), ButtonKind::Ghost) ClassList::new("button ghost zone-quick-select") RemoteQuickPart {owner:#Owner,kind:RemoteQuickPartKind::Select}
                on(choose(target.clone())) Children [
                    @zone_icon(icons.radio())
                    -- Node::default() ClassList::new("zone-quick-identity") Children [
                        Text({name.clone()}) ~{label} ClassList::new("zone-quick-name") TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
                        -- Text({host.clone()}) RemoteQuickPart {owner:#Owner,kind:RemoteQuickPartKind::Host} ClassList::new("zone-quick-host")
                        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
                        ~{source}
                    ]
                ]
                -- Node::default() ClassList::new("zone-quick-actions") Children [
                    @icon_button(icons.play(), i18n.t("player-play-pause")) RemoteQuickPart {owner:#Owner,kind:RemoteQuickPartKind::Play}
                    ClassList::new("button ghost icon-button zone-quick-play")
                    on(|event:On<TapActivate>, parts:Query<&RemoteQuickPart>, mut commands:Commands| { if let Ok(part)=parts.get(event.entity) { commands.trigger(RemoteQuickInput {owner:part.owner,action:RemoteQuickAction::Toggle}); } })
                    -- @icon_button(icons.pause(), i18n.t("player-play-pause")) RemoteQuickPart {owner:#Owner,kind:RemoteQuickPartKind::Pause}
                    ClassList::new("button ghost icon-button zone-quick-play")
                    on(|event:On<TapActivate>, parts:Query<&RemoteQuickPart>, mut commands:Commands| { if let Ok(part)=parts.get(event.entity) { commands.trigger(RemoteQuickInput {owner:part.owner,action:RemoteQuickAction::Toggle}); } })
                    -- @icon_button(icons.chevron_down(), i18n.t("zone-title")) RemoteQuickPart {owner:#Owner,kind:RemoteQuickPartKind::Expand}
                    ClassList::new("button ghost icon-button zone-quick-expand")
                    on(|event:On<TapActivate>, parts:Query<&RemoteQuickPart>, mut commands:Commands| { if let Ok(part)=parts.get(event.entity) { commands.trigger(ToggleRemoteQuick(part.owner)); } })
                ]
                -- Node::default() ClassList::new("zone-quick-volume") Children [
                    @slider(0.0, i18n.t("player-volume")) RemoteQuickPart {owner:#Owner,kind:RemoteQuickPartKind::Volume}
                    -- @volume_number(String::new()) RemoteQuickPart {owner:#Owner,kind:RemoteQuickPartKind::VolumeText}
                ]
            ]

        ]
    }
}

pub(super) fn sync_remote_expanded(world: &mut World, owner: Entity, expanded: bool) {
    let expand_button = world.get::<RemoteQuickParts>(owner).and_then(|parts| {
        parts
            .0
            .iter()
            .find_map(|(entity, kind)| matches!(kind, RemoteQuickPartKind::Expand).then_some(*entity))
    });
    if let Some(button) = expand_button
        && let Some(icons) = world
            .get_resource::<crate::plugin::svg_icon::ResSvgIcons>()
            .map(|icons| icons.icons.clone())
    {
        sync_expand_icon(world, button, expanded, &icons);
    }
    let existing = world.get::<RemoteQuickParts>(owner).and_then(|parts| {
        parts
            .0
            .iter()
            .find_map(|(entity, kind)| matches!(kind, RemoteQuickPartKind::Expanded).then_some(*entity))
    });
    if !expanded {
        if let Some(entity) = existing {
            retire_subtree(world, entity);
            let alive = world
                .get::<RemoteQuickParts>(owner)
                .map(|parts| {
                    parts
                        .0
                        .iter()
                        .copied()
                        .filter(|(entity, _)| world.get_entity(*entity).is_ok())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            world.entity_mut(owner).insert(RemoteQuickParts(alive));
        }
        return;
    }
    if existing.is_some() {
        return;
    }
    let Some(target) = world.get::<RemoteQuickCard>(owner).map(|card| card.target.clone()) else {
        return;
    };
    let icons = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    match world.spawn_scene(remote_details(owner, target, icons, i18n)) {
        Ok(mut entity) => {
            entity.insert(ChildOf(owner));
        }
        Err(error) => error!(?error, "could not mount expanded Zone details"),
    }
}
fn remote_details(owner: Entity, target: ZoneTarget, icons: SvgIconsArc, i18n: I18n) -> impl Scene {
    let open_details = details(target.clone());
    let cover_zone = format!("remote:{}:{}", target.host_endpoint_id, target.zone_id);
    let demand = NativeExpandedTarget {
        owner,
        target: target.clone(),
    };
    bsn! {
            Node::default() ClassList::new("zone-quick-expanded") RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Expanded}
            ~{demand} Children [
                Node::default() ClassList::new("zone-quick-track") RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Track} Children [
                    Node::default() ClassList::new("zone-quick-cover") ~{UiZoneId(cover_zone)} RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Cover} Children [
                        @ds::svg_icon(icons.music()) PlaybackCoverPlaceholder Visibility::Visible
                    ]
                    -- Node::default() ClassList::new("zone-quick-copy") Children [
                        Text::default() RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Title} ClassList::new("zone-quick-title") TextLayout::no_wrap()
                        -- Text::default() RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Artist} ClassList::new("zone-quick-host") TextLayout::no_wrap()
                    ]
                    -- @icon_button(icons.skip_back(),i18n.t("player-previous")) RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Previous}
                    on(|event:On<TapActivate>, parts:Query<&RemoteQuickPart>, mut commands:Commands| { if let Ok(part)=parts.get(event.entity) { commands.trigger(RemoteQuickInput {owner:part.owner,action:RemoteQuickAction::Previous}); } })
                    -- @icon_button(icons.skip_forward(),i18n.t("player-next")) RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Next}
                    on(|event:On<TapActivate>, parts:Query<&RemoteQuickPart>, mut commands:Commands| { if let Ok(part)=parts.get(event.entity) { commands.trigger(RemoteQuickInput {owner:part.owner,action:RemoteQuickAction::Next}); } })
                ]
                -- Node::default() ClassList::new("zone-quick-progress") RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::ProgressRow} Children [
                    Text::default() ClassList::new("zone-time") RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::CurrentTime}
                    -- @slider(0.0,i18n.t("player-progress")) RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Progress}
                    -- Text::default() ClassList::new("zone-time") RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::TotalTime}
                ]
                -- Text::default() ClassList::new("zone-quick-host") RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Status}
                -- Node::default() ClassList::new("zone-quick-outputs") Children [
                    @ds::button_with_content((), ButtonKind::Ghost) ClassList::new("button ghost zone-output-link") on(open_details) Children [
                        @zone_icon(icons.speaker())
                        -- Text::default() RemoteQuickPart {owner:owner,kind:RemoteQuickPartKind::Outputs} ClassList::new("zone-quick-host")
                        -- @zone_icon(icons.chevron_right())
                    ]
                    -- @quick_transfer(target, &icons, &i18n)
                ]
            ]
    }
}

fn authority(_: On<crate::ui::ui_event::ControlAuthorityChanged>, mut commands: Commands) {
    // Read the merged authority when applying, including the already-expanded
    // selection branch which intentionally does not schedule another Zone read.
    commands.queue(handlers::sync_native_authority);
}

/// Pointer lifetime is owned by the shared slider. This stores only the
/// authority accepted for that gesture; None keeps a failed capture invalid
/// until SliderInteractionEnd, rather than turning release into a fresh input.
#[derive(Component)]
pub(super) struct NativeProgressGesture(Option<RemoteQuickCard>);

fn commit_progress(
    event: On<ValueChange<f32>>,
    local: Query<(&UiZoneId, &ZonePopupProgressTotalMs), (With<ZonePopupProgressSlider>, With<NativeZonePresentation>)>,
    remote: Query<
        (
            &RemoteQuickPart,
            Option<&RemoteQuickSeekDrag>,
            Option<&NativeProgressGesture>,
            Has<InteractionDisabled>,
        ),
        (),
    >,
    cards: Query<(&RemoteQuickCard, Has<RemoteQuickUnavailable>)>,
    mut commands: Commands,
) {
    if !event.value.is_finite() {
        return;
    }
    let fraction = f64::from(event.value.clamp(0.0, 100.0)) / 100.0;
    if local.contains(event.source) {
        let source = event.source;
        let value = event.value;
        let final_value = event.is_final;
        commands.queue(move |world: &mut World| commit_local_seek(world, source, value, final_value));
    } else if let Ok((part, drag, gesture, disabled)) = remote.get(event.source)
        && matches!(part.kind, RemoteQuickPartKind::Progress)
    {
        let card = cards
            .get(part.owner)
            .ok()
            .filter(|(_, unavailable)| !unavailable)
            .map(|(card, _)| card);
        let snapshot = card.and_then(|card| card.snapshot.as_ref());
        if !event.is_final {
            // Snap previews before DragStart, and a track press may never drag.
            // Legacy DragStart is excluded for Native so it cannot rebind this.
            if gesture.is_none() {
                let captured = card.zip(snapshot).and_then(|(card, snapshot)| {
                    if disabled {
                        return None;
                    }
                    let entry = handlers::remote_quick_entry(snapshot)?;
                    let total_ms = snapshot.player.playback_position.as_ref()?.total_ms;
                    handlers::remote_quick_command(
                        card,
                        snapshot,
                        RemoteQuickAction::Seek {
                            entry: entry.clone(),
                            position_ms: (fraction * total_ms as f64) as u64,
                        },
                    )
                    .ok()?;
                    Some((card.clone(), RemoteQuickSeekDrag { entry, total_ms }))
                });
                let authority = captured.map(|(card, drag)| {
                    commands.entity(event.source).insert(drag);
                    card
                });
                commands.entity(event.source).insert(NativeProgressGesture(authority));
            }
            return;
        }
        if disabled {
            return;
        }
        let Some((card, snapshot)) = card.zip(snapshot) else {
            return;
        };
        let (entry, total) = if let Some(gesture) = gesture {
            let Some(start) = &gesture.0 else { return };
            // Command construction still uses the existing guard and receipt
            // path. Never recapture its authority from a replacement runtime.
            if start.target != card.target
                || start.viewer != card.viewer
                || start.membership_id != card.membership_id
                || start.snapshot.as_ref().map(|s| s.host_runtime_epoch) != Some(snapshot.host_runtime_epoch)
            {
                return;
            }
            let Some(drag) = drag else { return };
            (drag.entry.clone(), drag.total_ms)
        } else {
            // Keyboard steps are individual activations against current entry.
            let Some(entry) = handlers::remote_quick_entry(snapshot) else {
                return;
            };
            (
                entry,
                snapshot
                    .player
                    .playback_position
                    .as_ref()
                    .map_or(0, |position| position.total_ms),
            )
        };
        if total > 0 {
            commands.trigger(RemoteQuickInput {
                owner: part.owner,
                action: RemoteQuickAction::Seek {
                    entry,
                    position_ms: (fraction * total as f64) as u64,
                },
            });
        }
    }
}
fn end_progress(
    event: On<ds::SliderInteractionEnd>,
    sliders: Query<(), With<bevy::ui_widgets::Slider>>,
    mut commands: Commands,
) {
    if sliders.contains(event.entity) {
        commands.entity(event.entity).remove::<(
            handlers::ZonePopupProgressDragging,
            RemoteQuickSeekDrag,
            NativeProgressGesture,
            LocalSeekGesture,
        )>();
    }
}

#[cfg(test)]
mod native_progress_tests {
    use super::*;
    use crate::invoke_sender::InvokeSender;
    use bevy::{
        asset::AssetPlugin,
        camera::NormalizedRenderTarget,
        input::{
            ButtonState, InputPlugin,
            keyboard::{Key, KeyboardInput},
        },
        input_focus::{FocusedInput, InputFocusPlugin},
        picking::{
            backend::HitData,
            events::{
                Pointer, PointerCancel, PointerDrag, PointerDragEnd, PointerDragStart, PointerPress, PointerRelease,
            },
            hover::PointerCaptureMap,
            pointer::{Location, PointerButton, PointerId},
        },
        ui::{ComputedUiRenderTargetInfo, UiGlobalTransform, UiScale},
        ui_widgets::SliderPlugin,
        window::WindowPlugin,
    };
    use lianyin_share::structs::{
        invoke::{ControlZonePlaybackInvoke, Ivk, PlaybackReceipt},
        player_state::{PlaybackPosition, PlaybackState, PlayerState},
        query::PlayCursor,
        zone_control::{ZoneCapabilities, ZoneClientMembership, ZoneCommand, ZoneQueues},
    };

    #[derive(Resource, Default)]
    struct Tasks(Vec<AsyncTask>);

    fn fixture() -> (App, Entity, Entity) {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            WindowPlugin {
                primary_window: None,
                ..default()
            },
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            InputPlugin,
            InputFocusPlugin,
            SliderPlugin,
            ds::DesignSystemPlugin,
        ))
        .init_resource::<UiScale>()
        .init_resource::<PointerCaptureMap>()
        .init_resource::<Tasks>()
        .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(event.0.take())))
        .add_observer(handlers::on_remote_quick_input);
        install(&mut app);
        let target = crate::zone_test_support::target("quick-seek");
        let viewer = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        let membership_id = uuid::Uuid::from_u128(71);
        // Typed in-process fixture: only the real entry, permission and remote
        // identity requirements are supplied; no observation/bootstrap IO runs.
        let snapshot = ZoneSharedSnapshot {
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(72),
            snapshot_revision: 1,
            input_id: 1,
            playback_intent: PlaybackState::Paused,
            name: "Remote".into(),
            player: PlayerState {
                music_list_id: Some("queue".into()),
                play_cursor: Some(PlayCursor::ExplicitEntry {
                    entry_id: uuid::Uuid::from_u128(1).into(),
                }),
                playback_position: Some(PlaybackPosition {
                    current_ms: 20_000,
                    total_ms: 100_000,
                    ..default()
                }),
                ..default()
            },
            members: vec![ZoneClientMembership {
                endpoint_id: viewer,
                membership_id,
                relationship_epoch: 1,
                capabilities: ZoneCapabilities::ALL,
            }],
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            output_levels: Default::default(),
            output_device_names: default(),
            sync: default(),
            devices: vec![],
            queues: vec![],
            cleanup: vec![],
            queue_metadata: None,
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: vec![],
            },
        };
        let owner = app
            .world_mut()
            .spawn(RemoteQuickCard {
                target,
                viewer,
                membership_id,
                observation_generation: 1,
                snapshot: Some(std::sync::Arc::new(snapshot)),
            })
            .id();
        let slider = app
            .world_mut()
            .spawn_scene(super::slider(20.0, "Remote progress".into()))
            .unwrap()
            .id();
        app.world_mut().entity_mut(slider).insert((
            RemoteQuickPart {
                owner,
                kind: RemoteQuickPartKind::Progress,
            },
            ComputedNode {
                size: Vec2::new(100.0, 20.0),
                inverse_scale_factor: 1.0,
                ..default()
            },
            UiGlobalTransform::default(),
            ComputedUiRenderTargetInfo::default(),
        ));
        app.finish();
        app.cleanup();
        app.update();
        (app, owner, slider)
    }
    fn pointer(x: f32) -> Pointer {
        Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 100, height: 20 },
                position: Vec2::new(x, 0.0),
            },
        )
    }
    fn press(app: &mut App, entity: Entity, x: f32) {
        app.world_mut().trigger(PointerPress {
            entity,
            pointer: pointer(x),
            button: PointerButton::Primary,
            hit: HitData::new(entity, 0.0, None, None),
            count: 1,
        });
        app.world_mut().flush();
    }
    fn release(app: &mut App, entity: Entity, x: f32) {
        app.world_mut().trigger(PointerRelease {
            entity,
            pointer: pointer(x),
            button: PointerButton::Primary,
            hit: HitData::new(entity, 0.0, None, None),
        });
        app.world_mut().flush();
    }
    fn drag(app: &mut App, entity: Entity) {
        app.world_mut().trigger(PointerDragStart {
            entity,
            pointer: pointer(-30.0),
            button: PointerButton::Primary,
            hit: HitData::new(entity, 0.0, None, None),
        });
        app.world_mut().trigger(PointerDrag {
            entity,
            pointer: pointer(10.0),
            button: PointerButton::Primary,
            distance: Vec2::new(40.0, 0.0),
            delta: Vec2::new(40.0, 0.0),
        });
        app.world_mut().flush();
    }
    fn drag_end(app: &mut App, entity: Entity) {
        release(app, entity, 10.0);
        app.world_mut().trigger(PointerDragEnd {
            entity,
            pointer: pointer(10.0),
            button: PointerButton::Primary,
            distance: Vec2::new(40.0, 0.0),
        });
        app.world_mut().flush();
    }
    fn change_entry(app: &mut App, owner: Entity) {
        let mut card = app.world_mut().get_mut::<RemoteQuickCard>(owner).unwrap();
        let snapshot = std::sync::Arc::make_mut(card.snapshot.as_mut().unwrap());
        snapshot.snapshot_revision += 1;
        snapshot.input_id = 2;
        snapshot.player.play_cursor = Some(PlayCursor::ExplicitEntry {
            entry_id: uuid::Uuid::from_u128(2).into(),
        });
        snapshot.player.playback_position.as_mut().unwrap().total_ms = 200_000;
    }
    // Execute only the production task's typed Invoke boundary. The existing
    // remote shortcut tests own admission/receipt/refresh behavior in depth.
    async fn submitted(app: &mut App) -> Vec<ControlZonePlaybackInvoke> {
        let tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        let mut inputs = Vec::new();
        for mut task in tasks {
            let (tx, mut rx) = tokio::sync::mpsc::channel(2);
            let future = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: tx }));
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while let Some(request) = rx.recv().await {
                    // AsyncTask::playback keeps both control and refresh in
                    // the ordered request context; inspect the typed payload.
                    let Ivk::Sequenced { request, .. } = request else {
                        panic!("Native playback task must retain its ordered Invoke envelope");
                    };
                    match *request {
                        Ivk::ControlZonePlayback(reply, input) => {
                            let zone_id = input.target.zone_id.clone();
                            inputs.push(input);
                            reply.send(Ok(PlaybackReceipt::Handled { zone_id })).unwrap();
                        }
                        Ivk::GetZonePlaybackSnapshot(reply, _) => {
                            reply
                                .send(Err(anyhow::anyhow!("synthetic refresh unavailable")))
                                .unwrap();
                        }
                        _ => panic!("unexpected Invoke in Native seek"),
                    }
                }
                future.await.unwrap().unwrap();
            })
            .await
            .expect("bounded in-process Invoke task");
        }
        inputs
    }

    // T2: native pointer -> commit observer -> remote command guard -> typed
    // Invoke. Final-value-only tests cannot retain an entry across a track press.
    #[tokio::test]
    async fn native_remote_progress_retains_first_preview_identity_for_click_and_drag() {
        for (dragging, replace_epoch) in [(false, false), (true, false), (false, true)] {
            let (mut app, owner, slider) = fixture();
            press(&mut app, slider, if dragging { -30.0 } else { 25.0 });
            if replace_epoch {
                let mut card = app.world_mut().get_mut::<RemoteQuickCard>(owner).unwrap();
                std::sync::Arc::make_mut(card.snapshot.as_mut().unwrap()).host_runtime_epoch =
                    uuid::Uuid::from_u128(73);
            } else {
                change_entry(&mut app, owner);
            }
            if dragging {
                // DragStart must not overwrite the identity captured by press.
                drag(&mut app, slider);
                drag_end(&mut app, slider);
            } else {
                release(&mut app, slider, 25.0);
            }
            app.update();
            assert!(
                submitted(&mut app).await.is_empty(),
                "the A gesture must not seek replacement entry B"
            );
            assert!(app.world().get::<RemoteQuickSeekDrag>(slider).is_none());
        }
    }

    #[tokio::test]
    async fn native_remote_progress_failed_preview_capture_stays_invalid_until_end() {
        let (mut app, owner, slider) = fixture();
        {
            let mut card = app.world_mut().get_mut::<RemoteQuickCard>(owner).unwrap();
            std::sync::Arc::make_mut(card.snapshot.as_mut().unwrap()).caller_capabilities = ZoneCapabilities::default();
        }
        press(&mut app, slider, 25.0);
        {
            let mut card = app.world_mut().get_mut::<RemoteQuickCard>(owner).unwrap();
            std::sync::Arc::make_mut(card.snapshot.as_mut().unwrap()).caller_capabilities = ZoneCapabilities::ALL;
        }
        release(&mut app, slider, 25.0);
        app.update();
        assert!(
            submitted(&mut app).await.is_empty(),
            "release cannot recapture a previously denied gesture"
        );
        press(&mut app, slider, 25.0);
        release(&mut app, slider, 25.0);
        app.update();
        assert_eq!(
            submitted(&mut app).await.len(),
            1,
            "a new pointer activation may capture the restored permission"
        );
    }

    #[tokio::test]
    async fn native_remote_progress_valid_click_and_drag_submit_once() {
        for dragging in [false, true] {
            let (mut app, _, slider) = fixture();
            press(&mut app, slider, if dragging { -30.0 } else { 25.0 });
            if dragging {
                drag(&mut app, slider);
                drag_end(&mut app, slider);
            } else {
                release(&mut app, slider, 25.0);
            }
            app.update();
            let inputs = submitted(&mut app).await;
            assert_eq!(inputs.len(), 1, "Native final and legacy DragEnd cannot both submit");
            let ZoneCommand::Seek { entry, position_ms } = &inputs[0].command else {
                panic!("seek command")
            };
            assert!(matches!(
                entry,
                lianyin_share::structs::zone_control::ZoneEntryIntent::Queue { input_id: 1, .. }
            ));
            assert_eq!(*position_ms, if dragging { 60_000 } else { 75_000 });
            app.update();
            assert!(submitted(&mut app).await.is_empty());
        }
    }

    #[tokio::test]
    async fn native_remote_progress_cancel_or_disable_releases_entry_for_keyboard() {
        for disabled in [false, true] {
            let (mut app, owner, slider) = fixture();
            press(&mut app, slider, -30.0);
            if disabled {
                app.world_mut().entity_mut(slider).insert(InteractionDisabled);
                release(&mut app, slider, -30.0);
            } else {
                app.world_mut().trigger(PointerCancel {
                    entity: slider,
                    pointer: pointer(-30.0),
                    hit: HitData::new(slider, 0.0, None, None),
                });
            }
            app.update();
            assert!(submitted(&mut app).await.is_empty());
            assert!(app.world().get::<RemoteQuickSeekDrag>(slider).is_none());
            change_entry(&mut app, owner);
            app.world_mut().entity_mut(slider).remove::<InteractionDisabled>();
            app.world_mut().trigger(FocusedInput::new(
                slider,
                KeyboardInput {
                    key_code: KeyCode::ArrowRight,
                    logical_key: Key::ArrowRight,
                    state: ButtonState::Pressed,
                    text: None,
                    repeat: false,
                    window: slider,
                },
                slider,
            ));
            app.world_mut().flush();
            let inputs = submitted(&mut app).await;
            assert_eq!(inputs.len(), 1);
            let ZoneCommand::Seek { entry, position_ms } = &inputs[0].command else {
                panic!("keyboard seek")
            };
            assert!(
                matches!(
                    entry,
                    lianyin_share::structs::zone_control::ZoneEntryIntent::Queue { input_id: 2, .. }
                ),
                "keyboard must capture the current entry"
            );
            assert_eq!(*position_ms, 42_000, "keyboard uses current total duration");
        }
    }
}

#[derive(Clone)]
struct LocalSeekCapture {
    target: ZoneTarget,
    entry: lianyin_share::structs::zone_control::ZoneEntryIntent,
    total_ms: u64,
}
#[derive(Component)]
pub(super) struct LocalSeekGesture(Option<LocalSeekCapture>);

fn local_seek_capture(world: &World, source: Entity) -> Option<LocalSeekCapture> {
    if !shown(world, source) || world.get::<InteractionDisabled>(source).is_some() {
        return None;
    }
    let zone = &world.get::<UiZoneId>(source)?.0;
    let cache = world.get_resource::<crate::ui::player_state_cache::PlayerStateCache>()?;
    let viewer = cache.control_authority_snapshot.as_ref()?.local_endpoint_id?;
    let target = ZoneTarget {
        host_endpoint_id: viewer,
        zone_id: zone.clone(),
    };
    if !handlers::zone_popup_item_interaction_flags(cache, zone).controls_allowed() {
        return None;
    }
    let read = crate::ui::playback_projection::zone_summary_reader::read_zone_target_summary(cache, &target);
    if read.available {
        let snapshot = read.snapshot?;
        let total_ms = snapshot.player.playback_position.as_ref()?.total_ms;
        if total_ms == 0 {
            return None;
        }
        return Some(LocalSeekCapture {
            target,
            entry: handlers::remote_quick_entry(snapshot)?,
            total_ms,
        });
    }
    if cache.effective_current_target() != Some(&target)
        || !cache.current_action_allowed(lianyin_share::structs::permission::Permissions::ZONE_SEEK)
    {
        return None;
    }
    Some(LocalSeekCapture {
        target,
        entry: cache.current_entry_intent()?,
        total_ms: world.get::<ZonePopupProgressTotalMs>(source)?.total_ms,
    })
}

pub(super) fn commit_local_seek(world: &mut World, source: Entity, value: f32, final_value: bool) {
    if !value.is_finite() {
        return;
    }
    if !final_value {
        if world.get::<LocalSeekGesture>(source).is_none() {
            let capture = local_seek_capture(world, source);
            world
                .entity_mut(source)
                .insert((LocalSeekGesture(capture), handlers::ZonePopupProgressDragging));
        }
        return;
    }
    let capture = if let Some(gesture) = world.get::<LocalSeekGesture>(source) {
        gesture.0.clone()
    } else {
        local_seek_capture(world, source)
    };
    let current = local_seek_capture(world, source);
    let valid = capture
        .zip(current)
        .filter(|(start, current)| start.target == current.target && start.entry == current.entry);
    if let Ok(mut slider) = world.get_entity_mut(source) {
        slider.remove::<(LocalSeekGesture, handlers::ZonePopupProgressDragging)>();
    }
    let Some((capture, _)) = valid else { return };
    let position_ms = (f64::from(value.clamp(0.0, 100.0)) / 100.0 * capture.total_ms as f64) as u64;
    world.trigger(AsyncTask::playback(async move |ivk| {
        let zone = capture.target.zone_id.clone();
        let result = ivk
            .control_zone_playback(lianyin_share::structs::invoke::ControlZonePlaybackInvoke {
                target: capture.target,
                remote: None,
                command: lianyin_share::structs::zone_control::ZoneCommand::Seek {
                    entry: capture.entry,
                    position_ms,
                },
            })
            .await;
        Ok(crate::ui::observer::playback_failure::playback_invoke_command(
            result,
            "zone_popup_seek",
            Some(zone),
        ))
    }));
}

pub(super) fn cancel_invalid_local_seek(world: &mut World, root: Entity, target: &ZoneTarget) {
    let sliders = world
        .query_filtered::<Entity, With<LocalSeekGesture>>()
        .iter(world)
        .filter(|entity| {
            std::iter::successors(Some(*entity), |entity| {
                world.get::<ChildOf>(*entity).map(ChildOf::parent)
            })
            .any(|entity| entity == root)
        })
        .collect::<Vec<_>>();
    for slider in sliders {
        let current = local_seek_capture(world, slider);
        let valid = world
            .get::<LocalSeekGesture>(slider)
            .and_then(|gesture| gesture.0.as_ref())
            .zip(current.as_ref())
            .is_some_and(|(start, now)| &start.target == target && start.entry == now.entry);
        if !valid {
            cancel_input(world, slider);
        }
    }
}

pub(super) fn cancel_invalid_remote_seek(world: &mut World, owner: Entity, card: &RemoteQuickCard) {
    let sliders = world
        .get::<RemoteQuickParts>(owner)
        .map(|parts| {
            parts
                .0
                .iter()
                .filter_map(|(entity, kind)| matches!(kind, RemoteQuickPartKind::Progress).then_some(*entity))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for slider in sliders {
        let Some(drag) = world.get::<RemoteQuickSeekDrag>(slider) else {
            continue;
        };
        let entry_valid = card
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| handlers::remote_quick_entry(snapshot).as_ref() == Some(&drag.entry));
        let authority_valid = world.get::<NativeProgressGesture>(slider).is_none_or(|gesture| {
            gesture.0.as_ref().is_some_and(|start| {
                start.target == card.target
                    && start.membership_id == card.membership_id
                    && start.viewer == card.viewer
                    && start.snapshot.as_ref().map(|snapshot| snapshot.host_runtime_epoch)
                        == card.snapshot.as_ref().map(|snapshot| snapshot.host_runtime_epoch)
            })
        });
        if !entry_valid || !authority_valid {
            cancel_input(world, slider);
        }
    }
}
