use crate::router_setup::*;
use crate::router_setup::{PageArgs, PageNavigationState};
use crate::ui::playback_projection::context_reader::PlaybackSeekGesture;
use bevy::{
    ecs::world::CommandQueue,
    image::Image,
    picking::events::{PointerDragEnd, PointerDragStart},
    prelude::*,
    ui_widgets::{SliderValue, ValueChange},
};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SeekMusicInvoke},
    player_state::{PlaybackLoopMode, PlaybackOrderMode, PlaybackPosition, PlaybackState},
    playlist_order::WorkingOrderAuthorityState,
};

use crate::{
    i18n::I18n,
    playback_media::PlaybackMediaSource,
    plugin::{
        AsyncTask,
        back_navigation::{BackOutcome, BackTarget, BackTargetFamily, BackTargetKind},
        safe_area::SafeAreaInsets,
        svg_icon::ResSvgIcons,
    },
    router_setup::R_PLAYER,
    ui::{
        observer::playback_failure::{seek_invoke_command, trigger_missing_playback_zone_warning},
        playback_display_clock::{PlaybackDisplayClock, PlaybackDisplayClockSet},
        playback_projection::current_zone::CurrentZonePlaybackProjection,
        player_state_cache::{PlayerStateCache, PlayerStateHydrationState},
        ui_event::{MusicMetadataUpdated, RemoteCoversDownloaded},
    },
};

mod chrome;
mod cover;
mod more;
mod palette;
mod panel_host;
pub(crate) mod panels;
pub(crate) mod preferences;
mod queue_panel;
pub(crate) mod scene;
mod theme;
mod volume_panel;

pub(crate) use cover::{cached_cover_palette, cover_palette, load_cover_palette};
pub(crate) use lyrics::{effective_font as effective_lyric_font, font_source as lyric_font_source, install_typography};
pub(crate) use palette::CoverPalette;
pub(crate) use theme::ordinary_playback_colors;

#[derive(Component)]
pub(crate) enum OrdinaryZoneAnchor {
    Desktop,
    Compact,
}

pub(crate) fn open_visible_zone_panel(world: &mut World) {
    let opener = world
        .query_filtered::<(Entity, Option<&chrome::Action>), Or<(With<OrdinaryZoneAnchor>, With<chrome::Action>)>>()
        .iter(world)
        .find(|(entity, action)| {
            action.is_none_or(|action| *action == chrome::Action::Zone)
                && crate::ui::widget::zone_popup::surface::shown(world, *entity)
        })
        .map(|(entity, _)| entity);
    if let Some(opener) = opener {
        request_zone_panel(opener, &mut world.commands());
    }
}

pub(crate) fn request_zone_panel(opener: Entity, commands: &mut Commands) {
    commands.trigger(chrome::PanelRequested {
        opener,
        action: chrome::Action::Zone,
    });
}

mod zone_panel;
use crate::ui::widget::current_music_like as like;
use crate::ui::widget::playback_cover::PlaybackCoverRequest;
mod layout;
pub(crate) use layout::PlayerAppearance;
mod lyrics;
use layout::{apply_player_page_pane_visibility, sync_player_page_pane_visibility};
mod sections;
mod shortcuts;
mod state;

use self::state::execute_player_page_back;
use crate::ui::widget::control_bar::{PlaybackModeInvokeGate, PlaybackTimeLabel, format_time_ms};

pub(crate) fn resolve_player_back(current_route: Option<&str>, current_frame: Option<Entity>) -> Option<BackTarget> {
    if current_route != Some(R_PLAYER) {
        return None;
    }
    current_frame?;
    Some(BackTarget {
        kind: BackTargetKind::PagePrivate,
        family: BackTargetFamily::PlayerPage,
    })
}

pub(crate) fn execute_player_back(world: &mut World) -> BackOutcome {
    let Some(router) = world.get_resource::<PageNavigationState>() else {
        return BackOutcome::StaleIgnored;
    };
    if router.stack_snapshot().current_route_id.as_deref() != Some(R_PLAYER) {
        return BackOutcome::StaleIgnored;
    }
    with_page_navigation(world, execute_player_page_back);
    BackOutcome::PagePrivateBack
}

pub struct PlayerViewPlugin;

impl Plugin for PlayerViewPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PlayerPageCoverCache>()
            .init_resource::<PlayerPageCoverState>()
            .init_resource::<scene::LiveCover>()
            .init_resource::<preferences::Preferences>()
            .init_resource::<PlayerPagePaneState>()
            .init_resource::<lyrics::PlayerLyricsState>()
            .init_resource::<like::PlayerMusicLikeState>()
            .add_observer(chrome::mount_progress_hint)
            .add_systems(Startup, preload_stylesheet)
            .add_systems(
                Update,
                state::sync_lifecycle
                    .after(PageNavigationSet::Published)
                    .before(PlaybackDisplayClockSet::Consumers),
            )
            .add_systems(
                Update,
                (
                    sync_player_page,
                    sync_player_page_pane_visibility,
                    lyrics::observe_lyrics_manual_scroll.run_if(panel_host::content_visible),
                    lyrics::sync_player_lyrics_page,
                    chrome::sync_content.run_if(panel_host::content_visible),
                    shortcuts::dispatch.run_if(panel_host::content_visible),
                    chrome::sync_progress_hint.run_if(panel_host::content_visible),
                )
                    .chain()
                    .run_if(state::player_page_active)
                    .in_set(PlaybackDisplayClockSet::Consumers),
            )
            // The desktop bar also owns a like button while another page is open.
            .add_systems(
                Update,
                like::sync_player_music_like.in_set(PlaybackDisplayClockSet::Consumers),
            )
            .add_observer(chrome::on_action)
            .add_observer(chrome::on_progress_commit)
            .add_observer(chrome::on_progress_interaction_end)
            .add_observer(on_player_page_progress_drag_start)
            .add_observer(on_player_page_progress_slider_changed)
            .add_observer(on_player_page_progress_drag_end)
            .add_observer(on_remote_covers_downloaded_for_player_page)
            .add_observer(on_music_metadata_updated_for_player_page)
            .add_observer(like::on_player_music_like_activate)
            .add_observer(like::on_musiclist_changed_for_player_like)
            .add_observer(like::on_positions_changed_for_player_like)
            .add_observer(lyrics::on_music_metadata_updated_for_lyrics)
            .add_observer(lyrics::on_lyrics_auth_epoch_changed_for_player_page)
            .add_observer(lyrics::on_player_lyrics_retry_requested);
        lyrics::install_highlight(app);
        more::install(app);
    }
}

#[derive(Resource)]
struct PlayerStylesheet(Handle<bevy_flair::prelude::StyleSheet>);

fn preload_stylesheet(world: &mut World) {
    stylesheet(world);
}

pub(crate) fn surface_classes(world: &World) -> bevy_flair::prelude::ClassList {
    let mut classes = bevy_flair::prelude::ClassList::new("player");
    if world.contains_resource::<crate::ui::viewport::TouchControls>() {
        classes.add("ly-touch");
    }
    classes
}

/// Keep the page and its dialog styles loaded across route departures.
pub(crate) fn stylesheet(world: &mut World) -> Handle<bevy_flair::prelude::StyleSheet> {
    use bevy_flair::prelude::StyleSheet;
    if let Some(stylesheet) = world.get_resource::<PlayerStylesheet>() {
        return stylesheet.0.clone();
    }
    // Data-only hosts construct the same controls without the style loader.
    if !world.contains_resource::<Assets<StyleSheet>>() {
        return Handle::default();
    }
    let handle = world.resource::<AssetServer>().load("player/player.css");
    world.insert_resource(PlayerStylesheet(handle.clone()));
    handle
}

#[derive(Component, Default, Clone)]
struct PlayerPageRoot;

#[derive(Component, Default, Clone)]
struct PlayerPageContent;

#[derive(Component, Default, Clone)]
struct PlayerPageBody;

#[derive(Component, Default, Clone)]
struct PlayerPageCoverColumn;

#[derive(Component, Default, Clone)]
struct PlayerPageHeader;

#[derive(Component, Default, Clone)]
struct PlayerPageControls;

#[derive(Component, Default, Clone)]
struct PlayerPageTransportControls;

#[derive(Component, Default, Clone)]
struct PlayerPageProgressSection;

#[derive(Component, Default, Clone)]
struct PlayerPageLiveStatus;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageCover;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageCoverFrame;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageCoverSection;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageTrackInfoSection;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageTitle;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageArtist;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageCurrentTime;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageTotalTime;

#[derive(Component, Default, Clone)]
#[require(crate::ui::playback_display_clock::PlaybackProgressDisplay)]
pub(crate) struct PlayerPageProgress;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageLikeButton;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageProgressTotalMs {
    pub(crate) total_ms: u64,
}

#[derive(Component, Default, Clone)]
struct PlayerPageProgressDragging;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPagePlayPauseIconPlaying;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPagePlayPauseIconPaused;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPagePlayPauseLoading;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageLoopIconOff;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageLoopButton;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageLoopIconRepeat;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageLoopIconOne;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageOrderIconSequential;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageOrderButton;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageOrderIconShuffle;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPagePrevButton;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPagePlayPauseButton;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerPageNextButton;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlayerPagePane {
    Cover,
    Lyrics,
}

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlayerPagePaneState {
    active: PlayerPagePane,
}

impl Default for PlayerPagePaneState {
    fn default() -> Self {
        Self {
            active: PlayerPagePane::Cover,
        }
    }
}

#[derive(Resource, Default, Clone, PartialEq, Eq)]
struct PlayerPageCoverCache(Option<String>, Option<PlayerPageCoverTarget>);

#[derive(Clone, PartialEq, Eq)]
struct PlayerPageCoverTarget {
    source: PlaybackMediaSource,
    music_id: lianyin_share::structs::music::MusicId,
    observation_generation: u64,
    available: bool,
}

#[derive(Resource, Default, Clone)]
struct PlayerPageCoverState {
    cover_hash: String,
    owner: Option<Entity>,
    request: u64,
    pending: bool,
    loaded: bool,
}

/// The shared scene owns the sea and sleeve; Flair owns clear page controls.
pub fn build(world: &mut World, parent: Entity, _params: &PageArgs) -> Entity {
    use bevy::app::PropagateStop;
    use bevy_flair::prelude::*;
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let stylesheet = stylesheet(world);
    let root = world
        .spawn((
            ChildOf(parent),
            PlayerPageRoot,
            crate::ui::widget::audio_overlay::OverlayHost,
            Name::new("player_page"),
            Node {
                width: percent(100),
                height: percent(100),
                min_height: px(0),
                overflow: Overflow::clip(),
                ..default()
            },
            surface_classes(world),
            Styled::new(stylesheet),
            PropagateStop::<TextColor>::default(),
            PropagateStop::<TextFont>::default(),
        ))
        .id();
    if let Err(error) = world.entity_mut(root).apply_scene(sections::page(&icons, &i18n)) {
        error!(?error, "failed to create player page scene");
    }
    world.init_resource::<PlayerPagePaneState>();
    world.resource_mut::<PlayerPagePaneState>().active = PlayerPagePane::Cover;
    apply_player_page_pane_visibility(world, PlayerPagePane::Cover);
    root
}

fn player_page_command_zone_id(projection: &CurrentZonePlaybackProjection) -> Option<String> {
    projection.zone_id().map(str::to_owned)
}

fn player_page_capabilities(
    cache: &PlayerStateCache,
    zone_id: Option<&str>,
) -> lianyin_share::structs::zone_control::ZoneCapabilities {
    zone_id
        .and_then(|id| crate::ui::widget::control_bar::handlers::control_bar_capabilities(cache, id).ok())
        .unwrap_or_default()
}

fn player_page_needs_exact_reseed(cache: &PlayerStateCache) -> bool {
    cache.effective_current_hydration_state() != PlayerStateHydrationState::PlayerStateHydrated
}

pub(crate) fn on_player_enter(world: &mut World, _entity: Entity, _params: &PageArgs) {
    if !player_page_needs_exact_reseed(world.resource::<PlayerStateCache>()) {
        return;
    }

    if let Some(ingress) = world.get_resource::<crate::playback_ingress::PlaybackIngress>() {
        ingress.recovery.request();
    }
}

/// Cached, marker-scoped access to the mounted player's actual controls.
#[derive(bevy::ecs::system::SystemParam)]
struct PlayerPageUi<'w, 's> {
    projection: Option<Res<'w, CurrentZonePlaybackProjection>>,
    clock: Option<Res<'w, PlaybackDisplayClock>>,
    gate: Option<Res<'w, PlaybackModeInvokeGate>>,
    queue_surfaces: crate::ui::view::playlist::surface::QueueSurfaces<'w, 's>,
    queue_sorts: Query<'w, 's, &'static crate::ui::view::playlist::PlaylistCurrentSort>,
    cache: Res<'w, PlayerStateCache>,
    cover: ResMut<'w, PlayerPageCoverCache>,
    labels: Local<'s, PlayerTimeLabels>,
    texts: Query<
        'w,
        's,
        (
            Entity,
            Option<&'static mut Text>,
            Has<PlayerPageTitle>,
            Has<PlayerPageArtist>,
            Has<PlayerPageCurrentTime>,
        ),
        Or<(
            With<PlayerPageTitle>,
            With<PlayerPageArtist>,
            With<PlayerPageCurrentTime>,
            With<PlayerPageTotalTime>,
        )>,
    >,
    icons: Query<
        'w,
        's,
        (
            Entity,
            Option<&'static mut Visibility>,
            Has<PlayerPagePlayPauseIconPlaying>,
            Has<PlayerPagePlayPauseIconPaused>,
            Has<PlayerPagePlayPauseLoading>,
            Has<PlayerPageLoopIconOff>,
            Has<PlayerPageLoopIconRepeat>,
            Has<PlayerPageLoopIconOne>,
            Has<PlayerPageOrderIconSequential>,
            Has<ui_widget::Spinner>,
        ),
        Or<(
            With<PlayerPagePlayPauseIconPlaying>,
            With<PlayerPagePlayPauseIconPaused>,
            With<PlayerPagePlayPauseLoading>,
            With<PlayerPageLoopIconOff>,
            With<PlayerPageLoopIconRepeat>,
            With<PlayerPageLoopIconOne>,
            With<PlayerPageOrderIconSequential>,
            With<PlayerPageOrderIconShuffle>,
        )>,
    >,
    buttons: Query<
        'w,
        's,
        (
            Entity,
            Has<bevy::ui::InteractionDisabled>,
            Has<PlayerPageLoopButton>,
            Has<PlayerPageOrderButton>,
            Has<PlayerPagePlayPauseButton>,
        ),
        Or<(
            With<PlayerPagePrevButton>,
            With<PlayerPagePlayPauseButton>,
            With<PlayerPageNextButton>,
            With<PlayerPageLoopButton>,
            With<PlayerPageOrderButton>,
        )>,
    >,
    more: Query<'w, 's, (Entity, Has<bevy::ui::InteractionDisabled>), With<more::Trigger>>,
    progress: Query<
        'w,
        's,
        (
            Entity,
            Option<&'static mut PlayerPageProgressTotalMs>,
            Option<&'static SliderValue>,
            Has<PlayerPageProgressDragging>,
            Has<bevy::ui::InteractionDisabled>,
        ),
        With<PlayerPageProgress>,
    >,
    commands: Commands<'w, 's>,
}

#[derive(Default)]
struct PlayerTimeLabels {
    current: PlaybackTimeLabel,
    total: PlaybackTimeLabel,
}

/// Returns a cover update only when its identity changes. No full playback snapshot is copied.
fn sync_player_page_controls(ui: &mut PlayerPageUi, source: PlaybackMediaSource) -> Option<(Option<String>, bool)> {
    let empty = CurrentZonePlaybackProjection::default();
    let projection = ui.projection.as_deref().unwrap_or(&empty);
    let snapshot = projection.snapshot();
    let presentation = projection.presentation();
    let idle = presentation.idle;
    let position = if idle {
        Default::default()
    } else {
        projection.display_position(ui.clock.as_deref()).unwrap_or_default()
    };
    let loop_mode = snapshot
        .and_then(|state| state.loop_mode)
        .unwrap_or(PlaybackLoopMode::RepeatQueue);
    let order_mode = snapshot
        .and_then(|state| state.playback_order_mode)
        .unwrap_or(PlaybackOrderMode::Sequential);
    let playback_control = crate::ui::playback_projection::playback_control_for_display(
        snapshot.and_then(|state| state.playback_control),
        snapshot.and_then(|state| state.playback_state),
    );
    use lianyin_share::structs::permission::Permissions;
    let capabilities = player_page_capabilities(&ui.cache, projection.zone_id());
    let transport_allowed = !idle && capabilities.allows(Permissions::ZONE_TRANSPORT);
    let seek_allowed = !idle && !presentation.seek_blocked && capabilities.allows(Permissions::ZONE_SEEK);
    let pausing = snapshot.and_then(|state| state.playback_state) == Some(PlaybackState::Pausing);
    let has_queue = snapshot.is_some_and(|state| state.music_list_id.is_some());
    let shuffle_pending = snapshot
        .and_then(|state| state.active_working_order.as_ref())
        .is_some_and(|order| order.state == WorkingOrderAuthorityState::ShufflePending);
    for (entity, disabled, is_loop, is_order, is_play) in &ui.buttons {
        let allowed = if is_order {
            has_queue
                && transport_allowed
                && !pausing
                && !shuffle_pending
                && !ui.gate.as_ref().is_some_and(|gate| gate.order_in_flight)
                && ui
                    .queue_surfaces
                    .active_container()
                    .and_then(|owner| ui.queue_sorts.get(owner).ok())
                    .is_none_or(|current| current.write_gate.is_ready())
        } else if is_loop {
            has_queue && transport_allowed && !pausing && !ui.gate.as_ref().is_some_and(|gate| gate.loop_in_flight)
        } else {
            transport_allowed
                && (!pausing || (is_play && snapshot.is_some_and(|state| state.playback_control.is_some())))
                && (is_play || snapshot.is_none_or(|state| state.can_navigate()))
        };
        let next_disabled = !allowed;
        if disabled != next_disabled {
            if allowed {
                ui.commands.entity(entity).remove::<bevy::ui::InteractionDisabled>();
            } else {
                ui.commands.entity(entity).insert(bevy::ui::InteractionDisabled);
            }
        }
    }

    let more_disabled =
        idle || presentation.retain_track_details || snapshot.is_some_and(|state| state.has_input_background());
    for (entity, disabled) in &ui.more {
        if more_disabled != disabled {
            if more_disabled {
                ui.commands.entity(entity).insert(bevy::ui::InteractionDisabled);
            } else {
                ui.commands.entity(entity).remove::<bevy::ui::InteractionDisabled>();
            }
        }
    }

    let dragging = ui.progress.iter().any(|(_, _, _, dragging, _)| dragging);
    if idle {
        ui.labels.total.update(0);
    } else {
        ui.labels.total.update_total(position.total_ms);
    }
    if !dragging {
        ui.labels.current.update(position.current_ms);
    }
    for (entity, text, title, artist, current_time) in &mut ui.texts {
        let value = if title {
            projection.title_text()
        } else if artist {
            projection.artist_text()
        } else if current_time {
            if dragging {
                continue;
            }
            &ui.labels.current.text
        } else {
            &ui.labels.total.text
        };
        if let Some(mut text) = text {
            if text.as_str() != value {
                **text = value.to_owned();
            }
        } else {
            ui.commands.entity(entity).insert(Text::new(value));
        }
    }
    let slider_pct = progress_percentage(&position);
    for (entity, total, slider, _, disabled) in &mut ui.progress {
        if disabled == seek_allowed {
            if seek_allowed {
                ui.commands.entity(entity).remove::<bevy::ui::InteractionDisabled>();
            } else {
                ui.commands.entity(entity).insert(bevy::ui::InteractionDisabled);
            }
        }
        if let Some(mut total) = total {
            if total.total_ms != position.total_ms {
                total.total_ms = position.total_ms;
            }
        } else {
            ui.commands.entity(entity).insert(PlayerPageProgressTotalMs {
                total_ms: position.total_ms,
            });
        }
        if !dragging && slider.is_none_or(|value| value.0 != slider_pct) {
            ui.commands.entity(entity).insert(SliderValue(slider_pct));
        }
    }
    let pause_action =
        playback_control.next_action == lianyin_share::structs::player_state::PlaybackControlAction::Pause;
    let waiting = playback_control.waiting_for_playback;
    for (entity, visibility, playing, paused, loading, loop_off, loop_repeat, loop_one, sequential, spinner) in
        &mut ui.icons
    {
        let show = if loading {
            waiting
        } else if playing {
            !pause_action
        } else if paused {
            pause_action
        } else if loop_off {
            loop_mode == PlaybackLoopMode::OneShotQueue
        } else if loop_repeat {
            loop_mode == PlaybackLoopMode::RepeatQueue
        } else if loop_one {
            loop_mode == PlaybackLoopMode::RepeatOne
        } else if sequential {
            order_mode == PlaybackOrderMode::Sequential
        } else {
            order_mode == PlaybackOrderMode::Shuffle
        };
        let next = if show {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        if let Some(mut visibility) = visibility {
            if *visibility != next {
                *visibility = next;
            }
        } else {
            ui.commands.entity(entity).insert(next);
        }
        if loading && waiting != spinner {
            if waiting {
                ui.commands.entity(entity).insert(ui_widget::Spinner);
            } else {
                ui.commands.entity(entity).remove::<ui_widget::Spinner>();
            }
        }
    }
    let next_cover = projection.displayed_cover();
    if presentation.preparing_source {
        ui.cover.1.take();
        if ui.cover.0.as_deref() == next_cover {
            return None;
        }
        ui.cover.0 = next_cover.map(str::to_owned);
        return Some((ui.cover.0.clone(), false));
    }
    let music_id = snapshot.and_then(|state| state.music_id.clone());
    let (generation, available) = match &source {
        PlaybackMediaSource::Shared { entry, .. } => (
            ui.cache.view_observation_generation(&entry.target),
            ui.cache.shared_target_available(&entry.target),
        ),
        PlaybackMediaSource::Local => (0, true),
        PlaybackMediaSource::Unavailable | PlaybackMediaSource::Input { .. } => (0, false),
    };
    let cover_target = music_id.clone().map(|music_id| PlayerPageCoverTarget {
        source: source.clone(),
        music_id,
        observation_generation: generation,
        available,
    });
    let demand_changed = ui.cover.1 != cover_target;
    if demand_changed {
        ui.cover.1 = cover_target;
        if next_cover.is_none()
            && let Some(music_id) = music_id
        {
            ui.commands
                .trigger(PlaybackCoverRequest::new(source, String::new(), Some(music_id)).task());
        }
    }
    if ui.cover.0.as_deref() == next_cover && !demand_changed {
        None
    } else {
        let hash = next_cover.map(str::to_owned);
        ui.cover.0 = hash.clone();
        Some((hash, demand_changed))
    }
}

fn sync_player_page(
    pages: Query<Entity, With<PlayerPageRoot>>,
    mut ui: PlayerPageUi,
    mut state: ResMut<PlayerPageCoverState>,
    mut owner: Local<Option<Entity>>,
) {
    let page = pages.iter().next();
    if *owner != page {
        if ui.cover.0.is_some() {
            ui.cover.0 = None;
        }
        *owner = page;
    }
    if page.is_none() {
        if ui.cover.0.is_some() {
            ui.cover.0 = None;
        }
        if !state.cover_hash.is_empty() || state.owner.is_some() || state.pending || state.loaded {
            state.cover_hash.clear();
            state.owner = None;
            state.pending = false;
            state.loaded = false;
        }
        return;
    }
    let source = PlaybackMediaSource::from_projection(Some(&ui.cache), ui.projection.as_deref());
    let cover_update = sync_player_page_controls(&mut ui, source);
    if let Some((next_cover_hash, demand_changed)) = cover_update {
        if let Some(hash) = next_cover_hash {
            let replace_pending = demand_changed && state.pending;
            ui.commands
                .queue(move |world: &mut World| request_player_page_cover(world, hash, replace_pending));
        } else {
            state.cover_hash.clear();
            state.pending = false;
            state.loaded = false;
            ui.commands
                .queue(|world: &mut World| update_player_page_cover(world, None));
        }
    }
}

fn request_player_page_cover(world: &mut World, hash: String, refresh: bool) {
    let Some(owner) = world
        .query_filtered::<Entity, With<PlayerPageCover>>()
        .iter(world)
        .next()
    else {
        return;
    };
    let has_image = world.get::<ImageNode>(owner).is_some();
    let mut state = world.resource_mut::<PlayerPageCoverState>();
    let same = state.owner == Some(owner) && state.cover_hash == hash;
    if same && !refresh && (state.pending || (state.loaded && has_image)) {
        return;
    }
    state.owner = Some(owner);
    state.cover_hash = hash.clone();
    state.request = state.request.wrapping_add(1);
    state.pending = true;
    state.loaded = same && state.loaded;
    let request = state.request;
    // Keep the displayed image/palette during an asynchronous replacement.
    // Publishing the successful pair lets the shared renderer crossfade them;
    // only actual empty content or a failed current replacement clears it.
    let source = world
        .get_resource::<CurrentZonePlaybackProjection>()
        .and_then(CurrentZonePlaybackProjection::snapshot)
        .filter(|state| state.cover_hash.as_deref() == Some(hash.as_str()))
        .map(|_| PlaybackMediaSource::from_world(world))
        .unwrap_or(PlaybackMediaSource::Unavailable);
    world
        .commands()
        .trigger(load_player_page_cover_task(hash, owner, request, source));
}

fn load_player_page_cover_task(hash: String, owner: Entity, request: u64, source: PlaybackMediaSource) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let disk_hash = hash.clone();
        let (missing, decoded) = tokio::task::spawn_blocking(move || {
            let image = lianyin_share::load_decoded_cover_from_disk(&disk_hash);
            let missing = image.is_none();
            (
                missing,
                image.map(|image| cover::prepare_decoded_cover(&disk_hash, image)),
            )
        })
        .await?;
        let mut cq = if missing {
            PlaybackCoverRequest::new(source, hash.clone(), None).fetch(&ivk).await
        } else {
            CommandQueue::default()
        };
        cq.push(move |world: &mut World| finish_player_page_cover(world, hash, owner, request, decoded));
        Ok(cq)
    })
}

fn finish_player_page_cover(
    world: &mut World,
    hash: String,
    owner: Entity,
    request: u64,
    decoded: Option<cover::DecodedCover>,
) {
    if world.get::<PlayerPageCover>(owner).is_none() {
        return;
    }
    if world
        .get_resource::<CurrentZonePlaybackProjection>()
        .is_some_and(|projection| projection.target().is_some() && projection.displayed_cover() != Some(hash.as_str()))
    {
        return;
    }
    let mut state = world.resource_mut::<PlayerPageCoverState>();
    if state.owner != Some(owner) || state.request != request || state.cover_hash != hash {
        return;
    }
    state.pending = false;
    // A refresh failure for an already validated, identical hash may keep that
    // image. A new target has loaded=false and must not retain another track.
    if decoded.is_some() || !state.loaded {
        state.loaded = decoded.is_some();
        update_player_page_cover_if_current(world, &hash, decoded);
    }
}

fn on_remote_covers_downloaded_for_player_page(
    ev: On<RemoteCoversDownloaded>,
    mut commands: Commands,
    cover_state: Res<PlayerPageCoverState>,
) {
    if !cover_state.cover_hash.is_empty() && ev.0.cover_hashes.contains(&cover_state.cover_hash) {
        let hash = cover_state.cover_hash.clone();
        commands.queue(move |world: &mut World| request_player_page_cover(world, hash, true));
    }
}

fn on_music_metadata_updated_for_player_page(
    ev: On<MusicMetadataUpdated>,
    projection: Res<CurrentZonePlaybackProjection>,
    mut commands: Commands,
) {
    let Some(id) = projection.snapshot().and_then(|state| state.music_id.as_ref()) else {
        return;
    };
    let Some(meta) = ev.0.metas.iter().find(|meta| &meta.id == id) else {
        return;
    };
    if !meta.cover_hash.is_empty() {
        let hash = meta.cover_hash.clone();
        let music_id = id.clone();
        commands.queue(move |world: &mut World| {
            // Local catalog events never cross the displayed host entry namespace.
            // Recheck at application, since the target may change before Commands flush.
            if PlaybackMediaSource::from_world(world) == PlaybackMediaSource::Local
                && world
                    .resource::<CurrentZonePlaybackProjection>()
                    .snapshot()
                    .and_then(|state| state.music_id.as_ref())
                    == Some(&music_id)
            {
                request_player_page_cover(world, hash, false);
            }
        });
    }
}

fn on_player_page_progress_drag_start(
    ev: On<PointerDragStart>,
    mut commands: Commands,
    sliders: Query<(&PlayerPageProgressTotalMs, Has<PlayerPageProgressDragging>), With<PlayerPageProgress>>,
    cache: Res<crate::ui::player_state_cache::PlayerStateCache>,
) {
    if let Ok((total, dragging)) = sliders.get(ev.entity)
        && !dragging
        && let Some(gesture) = PlaybackSeekGesture::capture(&cache, total.total_ms)
    {
        commands.entity(ev.entity).insert((PlayerPageProgressDragging, gesture));
    }
}

fn on_player_page_progress_slider_changed(
    ev: On<ValueChange<f32>>,
    sliders: Query<&PlayerPageProgressTotalMs, With<PlayerPageProgress>>,
    mut current_time_q: Query<&mut Text, With<PlayerPageCurrentTime>>,
) {
    if let Ok(total_ms_comp) = sliders.get(ev.event_target()) {
        if total_ms_comp.total_ms == 0 {
            return;
        }
        let position_ms = ((ev.value.clamp(0.0, 100.0) as f64 / 100.0) * total_ms_comp.total_ms as f64) as u64;
        for mut text in &mut current_time_q {
            **text = format_time_ms(position_ms);
        }
    }
}

fn on_player_page_progress_drag_end(
    ev: On<PointerDragEnd>,
    mut commands: Commands,
    sliders: Query<
        (
            &SliderValue,
            Option<&PlaybackSeekGesture>,
            Has<ui_widget::design_system::DesignSlider>,
        ),
        With<PlayerPageProgress>,
    >,
    projection: Res<CurrentZonePlaybackProjection>,
    cache: Res<crate::ui::player_state_cache::PlayerStateCache>,
    mut display_clock: ResMut<PlaybackDisplayClock>,
    time: Res<Time<Real>>,
) {
    if let Ok((slider_value, gesture, native)) = sliders.get(ev.entity) {
        if native {
            return;
        }
        commands
            .entity(ev.entity)
            .remove::<(PlayerPageProgressDragging, PlaybackSeekGesture)>();
        commit_player_seek(
            &mut commands,
            &projection,
            &cache,
            &mut display_clock,
            &time,
            gesture,
            slider_value.0,
        );
    }
}

pub(crate) fn commit_player_seek(
    commands: &mut Commands,
    projection: &CurrentZonePlaybackProjection,
    cache: &PlayerStateCache,
    display_clock: &mut PlaybackDisplayClock,
    time: &Time<Real>,
    gesture: Option<&PlaybackSeekGesture>,
    value: f32,
) {
    let position_ms = gesture.map_or(0, |gesture| {
        ((value.clamp(0.0, 100.0) as f64 / 100.0) * gesture.total_ms as f64) as u64
    });
    commit_player_seek_position(commands, projection, cache, display_clock, time, gesture, position_ms);
}

fn commit_player_seek_position(
    commands: &mut Commands,
    projection: &CurrentZonePlaybackProjection,
    cache: &PlayerStateCache,
    display_clock: &mut PlaybackDisplayClock,
    time: &Time<Real>,
    gesture: Option<&PlaybackSeekGesture>,
    position_ms: u64,
) {
    let Some(zone_id) = player_page_command_zone_id(&projection) else {
        trigger_missing_playback_zone_warning(commands);
        return;
    };
    if projection.presentation().seek_blocked {
        return;
    }
    let Some(gesture) = gesture.filter(|gesture| gesture.is_current(cache)) else {
        return;
    };

    let guard = gesture.guard.clone();
    let entry = gesture.entry.clone();
    let position_ms = position_ms.min(gesture.total_ms);
    let playback_state = projection.snapshot().and_then(|state| state.playback_state);
    let local_seq = display_clock.set_local_seek_optimistic(
        zone_id.as_str(),
        position_ms,
        gesture.total_ms,
        playback_state,
        time.elapsed_secs_f64(),
    );
    commands.trigger(AsyncTask::playback(async move |ivk| {
        let result = ivk
            .seek_music(SeekMusicInvoke {
                guard,
                entry,
                position_ms,
            })
            .await;
        Ok(seek_invoke_command(result, "player_seek", zone_id, local_seq))
    }));
}

fn progress_percentage(position: &PlaybackPosition) -> f32 {
    if position.total_ms == 0 {
        0.0
    } else {
        ((position.current_ms as f64 / position.total_ms as f64) * 100.0) as f32
    }
}

fn update_player_page_cover(world: &mut World, decoded: Option<cover::DecodedCover>) {
    if world
        .query_filtered::<Entity, With<PlayerPageCover>>()
        .iter(world)
        .next()
        .is_none()
    {
        return;
    }
    let cover_handle = if let Some(cover::DecodedCover { cover, palette }) = decoded {
        let cover = world.resource_mut::<Assets<Image>>().add(cover);
        if let Some(mut live) = world.get_resource_mut::<scene::LiveCover>() {
            live.image = Some(cover.clone());
            live.palette = palette;
        }
        Some(cover)
    } else {
        if let Some(mut live) = world.get_resource_mut::<scene::LiveCover>() {
            *live = scene::LiveCover::default();
        }
        None
    };

    let cover_entities = {
        let mut cover_q = world.query_filtered::<Entity, With<PlayerPageCover>>();
        cover_q.iter(world).collect::<Vec<_>>()
    };
    for entity in cover_entities {
        if let Some(handle) = &cover_handle {
            world.commands().entity(entity).insert(ImageNode::new(handle.clone()));
        } else {
            world.commands().entity(entity).remove::<ImageNode>();
        }
    }
}

fn update_player_page_cover_if_current(
    world: &mut World,
    cover_hash: &str,
    cover_data: Option<cover::DecodedCover>,
) -> bool {
    let active_hash_matches = world
        .get_resource::<PlayerPageCoverState>()
        .is_some_and(|state| state.cover_hash == cover_hash);
    if active_hash_matches {
        update_player_page_cover(world, cover_data);
    }
    active_hash_matches
}

#[cfg(test)]
mod tests {
    fn sync_player_page(world: &mut bevy::prelude::World) {
        world
            .run_system_cached(super::sync_player_page)
            .expect("player fixture contains required resources");
    }
    use crate::router_setup::PageArgs;
    use bevy::{
        asset::AssetPlugin,
        camera::NormalizedRenderTarget,
        picking::{
            events::{Pointer, PointerDragEnd},
            pointer::{Location, PointerButton, PointerId},
        },
        ui_widgets::SliderValue,
    };
    use bevy::{
        prelude::{
            App, AssetServer, Assets, ChildOf, Children, DetectChanges, Display, Entity, Image, ImageNode,
            MinimalPlugins, Name, Node, On, ResMut, Resource, Text, Visibility, Window, With, World,
        },
        window::{PrimaryWindow, WindowResolution},
    };
    use bevy_resvg::prelude::SvgPlugin;
    use lianyin_share::structs::invoke::Ivk;
    use lianyin_share::structs::player_state::{
        PlaybackLoopMode, PlaybackOrderMode, PlaybackPosition, PlaybackState, PlayerState, ZoneAuthoritySummary,
        ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneSyncState,
    };
    use lianyin_share::structs::playlist_order::{QueueWorkingOrderSummary, WorkingOrderAuthorityState};
    use tokio::sync::mpsc;

    use crate::{
        i18n::build_i18n,
        invoke_sender::InvokeSender,
        plugin::{
            safe_area::SafeAreaInsets,
            svg_icon::{Icons, ResSvgIcons},
        },
        ui::{
            playback_display_clock::PlaybackDisplayClock,
            playback_projection::current_zone::{
                CurrentZonePlaybackProjection, project_current_zone_playback, refresh_current_zone_projection_resource,
            },
            player_state_cache::PlayerStateCache,
            ui_event::{MusicMetadataUpdated, WarningEvent},
            widget::control_bar::PlaybackModeInvokeGate,
        },
    };

    use super::{
        AsyncTask, PlayerPageArtist, PlayerPageCoverCache, PlayerPageCoverFrame, PlayerPageCoverState,
        PlayerPageCurrentTime, PlayerPageLoopButton, PlayerPageLoopIconOff, PlayerPageLoopIconOne,
        PlayerPageLoopIconRepeat, PlayerPageNextButton, PlayerPageOrderButton, PlayerPageOrderIconSequential,
        PlayerPageOrderIconShuffle, PlayerPagePane, PlayerPagePaneState, PlayerPagePlayPauseButton,
        PlayerPagePlayPauseIconPaused, PlayerPagePlayPauseIconPlaying, PlayerPagePrevButton, PlayerPageProgress,
        PlayerPageProgressDragging, PlayerPageProgressTotalMs, PlayerPageRoot, PlayerPageTitle, PlayerPageTotalTime,
        apply_player_page_pane_visibility, build, on_music_metadata_updated_for_player_page, on_player_enter,
        on_player_page_progress_drag_end, player_page_capabilities, update_player_page_cover_if_current,
    };

    #[derive(Resource, Default)]
    struct CapturedWarnings(Vec<String>);

    fn player_layout_test_app() -> App {
        let mut app = player_layout_test_base_app();
        let parent = app.world_mut().spawn_empty().id();
        build(app.world_mut(), parent, &PageArgs::default());
        app.world_mut().flush();
        app
    }

    pub(super) fn player_layout_test_base_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(AssetPlugin::default())
            .add_plugins(bevy::scene::ScenePlugin)
            .add_plugins(SvgPlugin);
        app.insert_resource(build_i18n("en"));
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app
    }

    fn named_entity(app: &mut App, expected: &str) -> Entity {
        app.world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == expected).then_some(entity))
            .unwrap_or_else(|| panic!("missing hierarchy entity {expected}"))
    }

    mod more_menu {
        use super::*;
        use crate::ui::widget::{
            music_detail_dialog::OpenMusicDetailDialog, music_item_menu::OpenMusiclistTargetPicker,
        };
        use bevy::{
            input::InputPlugin,
            input_focus::InputFocusPlugin,
            picking::{
                backend::HitData,
                events::{PointerClick, PointerPress, PointerRelease},
            },
            ui_widgets::{ButtonPlugin, MenuPlugin},
        };
        use lianyin_share::structs::music::{MusicId, TrackSelection};

        fn original_selection() -> TrackSelection {
            TrackSelection {
                member_id: 7,
                members: "7,9".into(),
            }
        }

        #[derive(Resource, Default)]
        struct Requests {
            selection: Option<TrackSelection>,
            add: Vec<MusicId>,
            info: Vec<(MusicId, MusicId, String, bool)>,
        }

        fn app(music_id: MusicId) -> App {
            let mut app = player_layout_test_base_app();
            // Real production scene and observers, with only in-memory input.
            // No Update schedule: this boundary does not need IO, layout or rendering.
            app.add_plugins((
                InputPlugin,
                InputFocusPlugin,
                ButtonPlugin,
                MenuPlugin,
                ui_widget::DragGuardPlugin,
                ui_widget::design_system::DesignSystemPlugin,
                super::super::PlayerViewPlugin,
            ))
            .init_resource::<Requests>()
            .add_observer(|event: On<OpenMusiclistTargetPicker>, mut requests: ResMut<Requests>| {
                requests.selection = event.selection.clone();
                requests.add.push(event.music_id.clone());
            })
            .add_observer(|event: On<OpenMusicDetailDialog>, mut requests: ResMut<Requests>| {
                requests.selection = event.fallback_meta.selection.clone();
                requests.info.push((
                    event.music_id.clone(),
                    event.fallback_meta.id.clone(),
                    event.fallback_meta.title.clone(),
                    event.unmaterialized_remote,
                ));
            });
            let target = crate::zone_test_support::target("more-zone");
            let mut cache = PlayerStateCache::default();
            cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(target.host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active { target },
                summaries: Vec::new(),
            });
            crate::zone_test_support::edit_facts(&mut cache, |facts| {
                facts.states_by_zone.insert(
                    "more-zone".into(),
                    PlayerState {
                        zone_id: "more-zone".into(),
                        music_id: Some(music_id),
                        track_selection: Some(original_selection()),
                        title: Some("Song A".into()),
                        artist: Some("Artist A".into()),
                        ..Default::default()
                    },
                );
            });
            app.insert_resource(project_current_zone_playback(&cache))
                .insert_resource(cache);
            let parent = app.world_mut().spawn_empty().id();
            build(app.world_mut(), parent, &PageArgs::default());
            app.world_mut().flush();
            app
        }

        fn click(app: &mut App, entity: Entity) {
            let pointer = || {
                Pointer::new(
                    PointerId::Mouse,
                    Location {
                        target: NormalizedRenderTarget::None { width: 1, height: 1 },
                        position: bevy::math::Vec2::ZERO,
                    },
                )
            };
            let hit = || HitData::new(entity, 0.0, None, None);
            // Native MenuButton activates on press. Native MenuItem requires its
            // press before click; its Activate then crosses the real TapActivate bridge.
            app.world_mut().trigger(PointerPress {
                entity,
                pointer: pointer(),
                button: PointerButton::Primary,
                hit: hit(),
                count: 1,
            });
            app.world_mut().flush();
            app.world_mut().trigger(PointerClick {
                entity,
                pointer: pointer(),
                button: PointerButton::Primary,
                hit: hit(),
                duration: std::time::Duration::ZERO,
                count: 1,
            });
            app.world_mut().flush();
            app.world_mut().trigger(PointerRelease {
                entity,
                pointer: pointer(),
                button: PointerButton::Primary,
                hit: hit(),
            });
            app.world_mut().flush();
        }

        // T2/default: real chrome -> native menu/input -> existing frontend business
        // events. A pure target/helper test would miss recapturing the current song
        // at click time. The picker/detail consumers and backend are outside this seam.
        #[test]
        fn player_more_local_actions_keep_music_from_menu_open() {
            let original: MusicId = uuid::Uuid::from_u128(41).into();
            let replacement: MusicId = uuid::Uuid::from_u128(42).into();
            for action in ["player-more-add-to-musiclist", "player-more-info"] {
                let mut app = app(original.clone());
                let more = named_entity(&mut app, "player-more");
                click(&mut app, more);
                let item = named_entity(&mut app, action);
                let panel = app
                    .world_mut()
                    .query::<&ui_widget::design_system::Popup>()
                    .iter(app.world())
                    .find(|popup| popup.trigger == more)
                    .expect("More opens the native popup through its trigger")
                    .panel;
                assert_eq!(app.world().get::<Visibility>(panel), Some(&Visibility::Visible));
                assert!(app.world().resource::<Requests>().add.is_empty());
                assert!(app.world().resource::<Requests>().info.is_empty());
                {
                    let mut cache = app.world_mut().resource_mut::<PlayerStateCache>();
                    crate::zone_test_support::edit_facts(&mut cache, |cache| {
                        let state = cache.states_by_zone.get_mut("more-zone").unwrap();
                        state.music_id = Some(replacement.clone());
                        state.track_selection = None;
                        state.title = Some("Song B".into());
                        state.artist = Some("Artist B".into());
                    });
                }
                refresh_current_zone_projection_resource(app.world_mut());
                click(&mut app, item);
                let requests = app.world().resource::<Requests>();
                assert_eq!(requests.selection, Some(original_selection()));
                if action == "player-more-add-to-musiclist" {
                    assert_eq!(requests.add, vec![original.clone()]);
                    assert!(requests.info.is_empty());
                } else {
                    assert!(requests.add.is_empty());
                    assert_eq!(
                        requests.info,
                        vec![(original.clone(), original.clone(), "Song A".into(), false)]
                    );
                }
            }
        }
    }

    #[test]
    fn ordinary_bars_leave_the_like_action_in_fullscreen() {
        use crate::ui::widget::{control_bar::build_control_bar, current_music_like::CurrentMusicLikeButton};
        let mut app = player_layout_test_app();
        let icons = app.world().resource::<ResSvgIcons>().icons.clone();
        let i18n = build_i18n("en");
        let bar = app.world_mut().spawn(build_control_bar(&icons, &i18n)).id();
        let buttons: Vec<_> = app
            .world_mut()
            .query_filtered::<Entity, With<CurrentMusicLikeButton>>()
            .iter(app.world())
            .collect();
        assert_eq!(buttons.len(), 1, "one fullscreen like action");
        let mut cursor = buttons[0];
        while let Some(parent) = app.world().get::<ChildOf>(cursor) {
            cursor = parent.parent();
            assert_ne!(cursor, bar);
        }
    }

    #[test]
    fn player_viewport_uses_current_scale_before_layout_catches_up() {
        use bevy::prelude::{FromWorld, Vec2, default};
        // T1: the layout adapter must use current UI logical units even when
        // the previous frame's measured node still has another scale/size.
        let mut world = World::new();
        world.insert_resource(bevy::ui::UiScale(1.25));
        let root = world
            .spawn((
                PlayerPageRoot,
                bevy::ui::ComputedNode {
                    size: Vec2::new(390.0, 844.0),
                    unrounded_size: Vec2::new(390.0, 844.0),
                    inverse_scale_factor: 1.0,
                    ..default()
                },
            ))
            .id();
        let window = world
            .spawn((
                Window {
                    resolution: WindowResolution::new(1500, 1000),
                    ..default()
                },
                PrimaryWindow,
            ))
            .id();
        let mut viewport = super::layout::PlayerViewportQueries::from_world(&mut world);
        assert_eq!(viewport.size(&world), Some(Vec2::new(1200.0, 800.0)));
        {
            let mut window = world.get_mut::<Window>(window).unwrap();
            window.resolution.set_scale_factor_override(Some(1.5));
            window.resolution.set(1500.0, 1000.0);
        }
        assert_eq!(
            viewport.size(&world),
            Some(Vec2::new(1200.0, 800.0)),
            "DPI is converted only once"
        );
        world.insert_resource(bevy::ui::UiScale(1.5));
        world.get_mut::<Window>(window).unwrap().resolution.set(1800.0, 1200.0);
        assert_eq!(viewport.size(&world), Some(Vec2::new(1200.0, 800.0)));
        world.despawn(window);
        world.entity_mut(root).insert(bevy::ui::ComputedNode {
            size: Vec2::new(1920.0, 1280.0),
            unrounded_size: Vec2::new(1920.0, 1280.0),
            inverse_scale_factor: 0.5,
            ..default()
        });
        assert_eq!(
            viewport.size(&world),
            Some(Vec2::new(960.0, 640.0)),
            "measured headless viewport remains valid"
        );
    }

    #[test]
    fn player_layout_projects_safe_area_without_rewriting_equivalent_frame() {
        let mut app = player_layout_test_app();
        app.insert_resource(SafeAreaInsets {
            structural_top: 28.0,
            navigation_top: 42.0,
            navigation_left: 36.0,
            navigation_right: 38.0,
            navigation_bottom: 48.0,
            initialized: true,
            ..Default::default()
        });
        app.world_mut().spawn((
            Window {
                resolution: WindowResolution::new(390, 844),
                ..Default::default()
            },
            PrimaryWindow,
        ));
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
        let root = named_entity(&mut app, "player_page");
        let mut style = app
            .world()
            .get::<bevy_flair::prelude::InlineStyle>(root)
            .unwrap()
            .clone();
        for (key, value) in [
            ("top", "42.00px"),
            ("left", "36.00px"),
            ("right", "38.00px"),
            ("bottom", "48.00px"),
        ] {
            assert_eq!(style.get(&format!("--player-{key}-inset")), Some(value));
        }
        app.world_mut().clear_trackers();
        // A new OS observation with identical visible edges must not re-style the page.
        app.world_mut().resource_mut::<SafeAreaInsets>().generation += 1;
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
        assert!(
            !app.world()
                .entity(root)
                .get_ref::<bevy_flair::prelude::InlineStyle>()
                .unwrap()
                .is_changed()
        );
    }

    #[test]
    fn player_page_scale_updates_the_existing_composition() {
        // T2: production Scene construction + preference/layout projection.
        // This protects relative magnification, not CSS/GPU or DPI rendering.
        use bevy_flair::prelude::InlineStyle;
        let mut app = player_layout_test_app();
        app.world_mut().spawn((
            Window {
                resolution: WindowResolution::new(1200, 800),
                ..Default::default()
            },
            PrimaryWindow,
        ));
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
        let root = named_entity(&mut app, "player_page");
        let mut original = app.world().get::<InlineStyle>(root).unwrap().clone();
        for percent in [50, 125, 100] {
            let prefs = serde_json::from_value(serde_json::json!({"scale_percent": percent})).unwrap();
            app.insert_resource(super::preferences::Preferences::new(prefs));
            apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
            let mut current = app.world().get::<InlineStyle>(root).unwrap().clone();
            for key in [
                "--player-unit",
                "--player-cover-size",
                "--player-title-size",
                "--player-body-gap",
            ] {
                let length = |s: &str| s.strip_suffix("px").unwrap().parse::<f32>().unwrap();
                let expected = length(original.get(key).unwrap()) * percent as f32 / 100.0;
                let actual = length(current.get(key).unwrap());
                assert!(
                    (actual - expected).abs() < 0.02,
                    "{key} at {percent}%: {actual} vs {expected}"
                );
            }
        }
    }

    #[test]
    fn fullscreen_quick_panel_hides_resident_underlays_and_restores_them() {
        // Production scene, popover and responsive host; only the native
        // open/close Visibility input is supplied directly. GPU checked on device.
        use super::{chrome, panel_host, scene};
        use bevy::scene::WorldSceneExt;
        use ui_widget::design_system as ds;
        let mut app = player_layout_test_app();
        app.init_resource::<Assets<Image>>();
        panel_host::install(&mut app);
        let window = app
            .world_mut()
            .spawn((
                Window {
                    resolution: WindowResolution::new(390, 844),
                    ..Default::default()
                },
                PrimaryWindow,
            ))
            .id();
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
        let root = named_entity(&mut app, "player_page");
        let opener = named_entity(&mut app, "player-queue");
        let dock = named_entity(&mut app, "player-dock");
        let content = named_entity(&mut app, "player_page_content");
        let background = named_entity(&mut app, "player-scene-background");
        assert!(app.world().get::<chrome::Dock>(dock).is_some());
        assert!(app.world().get::<scene::Background>(background).is_some());
        app.world_mut()
            .entity_mut(dock)
            .insert(bevy_liquid_glass::GlassNode::default());
        let node = app.world().get::<Node>(dock).unwrap().clone();
        let panel = app
            .world_mut()
            .spawn_scene(ds::popover("Queue".into(), opener, panel_host::placement(), false, ()))
            .unwrap()
            .id();
        app.world_mut().entity_mut(panel).insert((
            panel_host::PanelHost::new(root, opener),
            ChildOf(opener),
            Visibility::Visible,
        ));
        app.update();
        assert_eq!(app.world().get::<ChildOf>(panel).unwrap().parent(), root);
        for entity in [background, content] {
            assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Hidden));
        }
        assert_eq!(app.world().get::<Visibility>(panel), Some(&Visibility::Visible));
        assert_eq!(app.world().get::<Node>(dock), Some(&node));
        assert!(app.world().get::<bevy_liquid_glass::GlassNode>(dock).is_some());

        // A desktop popover exposes the scene; the opener and its dock must
        // be restored before the panel is reattached to that opener.
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set_physical_resolution(1200, 800);
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
        app.update();
        assert_eq!(app.world().get::<ChildOf>(panel).unwrap().parent(), opener);
        for entity in [background, content] {
            assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Inherited));
        }
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set_physical_resolution(390, 844);
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
        app.update();
        app.world_mut().entity_mut(panel).insert(Visibility::Hidden);
        app.update();
        for entity in [background, content] {
            assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Inherited));
        }
        assert!(app.world().get::<bevy_liquid_glass::GlassNode>(dock).is_some());
    }

    #[test]
    fn fullscreen_zone_close_restores_underlay_before_returning_focus() {
        // T2: real player scene, Zone open observer and retained-popover close.
        // Input/focus are in memory and async reads are captured, not executed.
        use super::{chrome, panel_host, zone_panel};
        use bevy::{
            input::InputPlugin,
            input_focus::{FocusCause, InputFocus, InputFocusPlugin},
            prelude::UiScale,
            ui_widgets::{ButtonPlugin, MenuPlugin, RequestClose},
            window::WindowPlugin,
        };
        use ui_widget::design_system as ds;

        let mut app = player_layout_test_base_app();
        app.add_plugins((
            WindowPlugin {
                primary_window: None,
                ..Default::default()
            },
            InputPlugin,
            InputFocusPlugin,
            ButtonPlugin,
            MenuPlugin,
            ds::DesignSystemPlugin,
        ))
        .init_resource::<Assets<Image>>()
        .init_resource::<UiScale>()
        .init_resource::<CapturedPlayerPageTasks>()
        .add_observer(capture_player_page_task);
        panel_host::install(&mut app);
        zone_panel::install(&mut app);
        let parent = app.world_mut().spawn_empty().id();
        build(app.world_mut(), parent, &PageArgs::default());
        app.world_mut().flush();
        app.world_mut().spawn((
            Window {
                resolution: WindowResolution::new(390, 844),
                ..Default::default()
            },
            PrimaryWindow,
        ));
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
        let root = named_entity(&mut app, "player_page");
        let opener = named_entity(&mut app, "player-region");
        let content = named_entity(&mut app, "player_page_content");
        let background = named_entity(&mut app, "player-scene-background");
        app.world_mut().trigger(chrome::PanelRequested {
            action: chrome::Action::Zone,
            opener,
        });
        app.world_mut().flush();
        app.update();
        let panel = app.world().get::<zone_panel::PlayerZonePanel>(root).unwrap().0;
        assert_eq!(app.world().get::<ChildOf>(panel).unwrap().parent(), root);
        for entity in [background, content] {
            assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Hidden));
        }
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(panel, FocusCause::Navigated);
        app.world_mut().trigger(RequestClose { source: panel });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(opener));
        for entity in [background, content] {
            assert_eq!(app.world().get::<Visibility>(entity), Some(&Visibility::Inherited));
        }
        assert_eq!(app.world().get::<Node>(panel).unwrap().display, Display::None);

        // A genuinely hidden page must still prevent focus restoration.
        app.world_mut().trigger(chrome::PanelRequested {
            action: chrome::Action::Zone,
            opener,
        });
        app.world_mut().flush();
        app.update();
        app.world_mut().get_mut::<Node>(root).unwrap().display = Display::None;
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(panel, FocusCause::Navigated);
        app.world_mut().trigger(RequestClose { source: panel });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<InputFocus>().get(), None);
    }

    #[derive(Resource, Default)]
    pub(super) struct CapturedPlayerPageTasks(pub(super) Vec<AsyncTask>);

    pub(super) fn capture_player_page_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedPlayerPageTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    fn player_page_entry_test_app(cache: PlayerStateCache) -> App {
        let mut app = App::new();
        app.insert_resource(cache)
            .init_resource::<CapturedPlayerPageTasks>()
            .add_observer(capture_player_page_task);
        app
    }

    struct TestEntities {
        title: Entity,
        artist: Entity,
        current_time: Entity,
        total_time: Entity,
        progress: Entity,
        play_icon: Entity,
        pause_icon: Entity,
        loop_off: Entity,
        loop_repeat: Entity,
        loop_one: Entity,
        loop_button: Entity,
        order_button: Entity,
        prev_button: Entity,
        play_pause_button: Entity,
        next_button: Entity,
        order_sequential: Entity,
        order_shuffle: Entity,
    }

    fn setup_world(
        playback_state: Option<PlaybackState>,
        loop_mode: PlaybackLoopMode,
        order_mode: PlaybackOrderMode,
    ) -> (World, TestEntities) {
        let mut world = World::default();
        world.insert_resource(PlayerPageCoverCache::default());
        world.insert_resource(PlayerPageCoverState::default());
        // This fixture reads only packaged/static locale assets through build_i18n;
        // it does not access user paths, write files, or use the network. Asset loading may
        // initialize an in-process read-only asset-root cache, but does not mutate business state.
        // I18n remains available to the scene and action fixtures.
        world.insert_resource(build_i18n("zh-CN"));

        let mut cache = PlayerStateCache::default();
        cache.last_applied_current_zone = Some("zone-a".to_string());
        cache.apply_control_authority_snapshot(&lianyin_share::structs::player_state::ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: lianyin_share::structs::player_state::ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".to_string(),
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    title: Some("Song A".to_string()),
                    artist: Some("Artist A".to_string()),
                    playback_position: Some(PlaybackPosition {
                        current_ms: 30_000,
                        total_ms: 180_000,
                        buffer_fill: 0.0,
                    }),
                    playback_state,
                    loop_mode: Some(loop_mode),
                    playback_order_mode: Some(order_mode),
                    ..Default::default()
                },
            );
        });
        world.insert_resource(project_current_zone_playback(&cache));
        world.insert_resource(cache);

        world.spawn(PlayerPageRoot);
        let title = world.spawn((PlayerPageTitle, Text::new(""))).id();
        let artist = world.spawn((PlayerPageArtist, Text::new(""))).id();
        let current_time = world.spawn((PlayerPageCurrentTime, Text::new("0:00"))).id();
        let total_time = world.spawn((PlayerPageTotalTime, Text::new("0:00"))).id();
        let progress = world
            .spawn((
                PlayerPageProgress,
                PlayerPageProgressTotalMs { total_ms: 0 },
                SliderValue(0.0),
            ))
            .id();
        let play_icon = world
            .spawn((PlayerPagePlayPauseIconPlaying, Visibility::Inherited))
            .id();
        let pause_icon = world.spawn((PlayerPagePlayPauseIconPaused, Visibility::Hidden)).id();
        let loop_off = world.spawn((PlayerPageLoopIconOff, Visibility::Hidden)).id();
        let loop_repeat = world.spawn((PlayerPageLoopIconRepeat, Visibility::Inherited)).id();
        let loop_one = world.spawn((PlayerPageLoopIconOne, Visibility::Hidden)).id();
        let loop_button = world.spawn(PlayerPageLoopButton).id();
        let order_button = world.spawn(PlayerPageOrderButton).id();
        let prev_button = world.spawn(PlayerPagePrevButton).id();
        let play_pause_button = world.spawn(PlayerPagePlayPauseButton).id();
        let next_button = world.spawn(PlayerPageNextButton).id();
        let order_sequential = world.spawn((PlayerPageOrderIconSequential, Visibility::Inherited)).id();
        let order_shuffle = world.spawn((PlayerPageOrderIconShuffle, Visibility::Hidden)).id();

        (
            world,
            TestEntities {
                title,
                artist,
                current_time,
                total_time,
                progress,
                play_icon,
                pause_icon,
                loop_off,
                loop_repeat,
                loop_one,
                loop_button,
                order_button,
                prev_button,
                play_pause_button,
                next_button,
                order_sequential,
                order_shuffle,
            },
        )
    }

    #[test]
    fn sync_player_page_updates_icon_visibility_and_time_labels() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatOne,
            PlaybackOrderMode::Sequential,
        );

        sync_player_page(&mut world);
        world.flush();
        assert_eq!(world.get::<Visibility>(ids.loop_off), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.loop_repeat), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.loop_one), Some(&Visibility::Inherited));
        assert_eq!(
            world.get::<Visibility>(ids.order_sequential),
            Some(&Visibility::Inherited)
        );
        assert_eq!(world.get::<Visibility>(ids.order_shuffle), Some(&Visibility::Hidden));
        assert_eq!(
            **world.get::<Text>(ids.current_time).expect("current time exists"),
            "0:30"
        );
        assert_eq!(**world.get::<Text>(ids.total_time).expect("total time exists"), "3:00");
        assert_eq!(world.get::<Visibility>(ids.play_icon), Some(&Visibility::Inherited));
        assert_eq!(world.get::<Visibility>(ids.pause_icon), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.loop_off), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.loop_repeat), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.loop_one), Some(&Visibility::Inherited));
        assert_eq!(
            world.get::<Visibility>(ids.order_sequential),
            Some(&Visibility::Inherited)
        );
        assert_eq!(world.get::<Visibility>(ids.order_shuffle), Some(&Visibility::Hidden));
        assert_eq!(
            world
                .get::<PlayerPageProgressTotalMs>(ids.progress)
                .map(|value| value.total_ms),
            Some(180_000)
        );

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").expect("zone state exists");
                state.playback_state = Some(PlaybackState::Playing);
                state.loop_mode = Some(PlaybackLoopMode::OneShotQueue);
                state.playback_order_mode = Some(PlaybackOrderMode::Shuffle);
            });
        }
        refresh_current_zone_projection_resource(&mut world);

        sync_player_page(&mut world);
        world.flush();

        assert_eq!(world.get::<Visibility>(ids.play_icon), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.pause_icon), Some(&Visibility::Inherited));
        assert_eq!(world.get::<Visibility>(ids.loop_off), Some(&Visibility::Inherited));
        assert_eq!(world.get::<Visibility>(ids.loop_repeat), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.loop_one), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.order_sequential), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.order_shuffle), Some(&Visibility::Inherited));
    }

    #[test]
    fn sync_player_page_prefers_display_clock_effective_position() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Playing),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );
        let mut display_clock = PlaybackDisplayClock::default();
        display_clock.refresh_from_projection_at(world.resource::<CurrentZonePlaybackProjection>(), Some(1), 12.0, 0.0);
        display_clock.set_local_seek_optimistic("zone-a", 90_000, 180_000, Some(PlaybackState::Playing), 12.0);
        world.insert_resource(display_clock);

        sync_player_page(&mut world);
        world.flush();

        assert_eq!(
            **world.get::<Text>(ids.current_time).expect("current time exists"),
            "1:30"
        );
        assert_eq!(world.get::<SliderValue>(ids.progress).map(|value| value.0), Some(50.0));
        assert_eq!(
            world
                .get::<PlayerPageProgressTotalMs>(ids.progress)
                .map(|value| value.total_ms),
            Some(180_000)
        );
    }

    #[test]
    fn sync_player_page_preserves_drag_value_when_display_clock_advances() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Playing),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );
        let mut display_clock = PlaybackDisplayClock::default();
        display_clock.refresh_from_projection_at(world.resource::<CurrentZonePlaybackProjection>(), Some(1), 12.0, 0.0);
        display_clock.set_local_seek_optimistic("zone-a", 90_000, 180_000, Some(PlaybackState::Playing), 12.0);
        world.insert_resource(display_clock);
        world
            .entity_mut(ids.progress)
            .insert((PlayerPageProgressDragging, SliderValue(12.5)));
        world.entity_mut(ids.current_time).insert(Text::new("0:22"));

        sync_player_page(&mut world);
        world.flush();

        assert_eq!(world.get::<SliderValue>(ids.progress).map(|value| value.0), Some(12.5));
        assert_eq!(
            **world.get::<Text>(ids.current_time).expect("current time exists"),
            "0:22"
        );
        assert_eq!(**world.get::<Text>(ids.total_time).expect("total time exists"), "3:00");
    }

    #[test]
    fn player_page_seek_without_authority_zone_warns() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<CurrentZonePlaybackProjection>()
            .init_resource::<crate::ui::player_state_cache::PlayerStateCache>()
            .init_resource::<PlaybackDisplayClock>()
            .init_resource::<CapturedWarnings>()
            .add_observer(on_player_page_progress_drag_end)
            .add_observer(|event: On<WarningEvent>, mut warnings: ResMut<CapturedWarnings>| {
                warnings.0.push(event.i18n_key.clone());
            });
        let progress = app
            .world_mut()
            .spawn((
                PlayerPageProgress,
                PlayerPageProgressDragging,
                PlayerPageProgressTotalMs { total_ms: 180_000 },
                SliderValue(50.0),
            ))
            .id();

        app.world_mut().trigger(PointerDragEnd {
            pointer: Pointer::new(
                PointerId::Mouse,
                Location {
                    target: NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Default::default(),
                },
            ),
            entity: progress,
            button: PointerButton::Primary,
            distance: Default::default(),
        });
        app.world_mut().flush();

        assert_eq!(
            app.world().resource::<CapturedWarnings>().0,
            vec!["playback-no-active-zone"]
        );
        assert!(!app.world().entity(progress).contains::<PlayerPageProgressDragging>());
    }

    #[test]
    fn player_page_equivalent_write_guard_progress_change_preserves_static_ticks() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Playing),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );

        sync_player_page(&mut world);
        world.flush();
        world.clear_trackers();

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |facts| {
                facts
                    .states_by_zone
                    .get_mut("zone-a")
                    .expect("zone state exists")
                    .playback_position
                    .as_mut()
                    .expect("playback position exists")
                    .current_ms = 30_001;
            });
        }
        refresh_current_zone_projection_resource(&mut world);

        sync_player_page(&mut world);
        world.flush();

        assert_eq!(
            world.get::<SliderValue>(ids.progress).map(|value| value.0),
            Some(30_001.0 / 1_800.0)
        );
        assert!(
            world
                .entity(ids.progress)
                .get_ref::<SliderValue>()
                .expect("slider value")
                .is_changed()
        );
        for entity in [ids.title, ids.artist, ids.current_time, ids.total_time] {
            assert!(
                !world.entity(entity).get_ref::<Text>().expect("text").is_changed(),
                "equivalent text should not be rewritten"
            );
        }
        for entity in [
            ids.play_icon,
            ids.pause_icon,
            ids.loop_off,
            ids.loop_repeat,
            ids.loop_one,
            ids.order_sequential,
            ids.order_shuffle,
        ] {
            assert!(
                !world
                    .entity(entity)
                    .get_ref::<Visibility>()
                    .expect("visibility")
                    .is_changed(),
                "equivalent visibility should not be rewritten"
            );
        }
        assert!(
            !world
                .entity(ids.progress)
                .get_ref::<PlayerPageProgressTotalMs>()
                .expect("progress total")
                .is_changed(),
            "equivalent progress total should not be rewritten"
        );
    }

    #[test]
    fn player_page_equivalent_write_guard_preserves_disabled_ticks() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );

        sync_player_page(&mut world);
        world.flush();
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.loop_button).is_some());
        world.clear_trackers();

        sync_player_page(&mut world);
        world.flush();

        for entity in [
            ids.loop_button,
            ids.order_button,
            ids.prev_button,
            ids.play_pause_button,
            ids.next_button,
        ] {
            assert!(
                !world
                    .entity(entity)
                    .get_ref::<bevy::ui::InteractionDisabled>()
                    .expect("disabled marker")
                    .is_changed(),
                "equivalent disabled state should not be rewritten"
            );
        }

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").expect("zone state exists");
                state.music_list_id = Some("queue-a".to_string());
                cache.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                    control_authority_revision: 2,
                    authority: ZoneControlAuthorityState::Active {
                        target: crate::zone_test_support::target("zone-a".to_string()),
                    },
                    summaries: vec![ZoneAuthoritySummary {
                        zone_id: "zone-a".to_string(),
                        sync_state: ZoneSyncState::Disabled,
                        snapshot_version: Some(1),
                        can_accept_controls: true,
                        is_available: true,
                    }],
                });
            });
        }
        refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        world.flush();
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.loop_button).is_none());
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.order_button).is_none());

        let mut retained_queue = crate::ui::view::playlist::test_playlist_current_sort("queue-a", None);
        let mutation = retained_queue.write_gate.begin_mutation().unwrap();
        assert!(retained_queue.write_gate.block_mutation(mutation));
        world.spawn(retained_queue);
        sync_player_page(&mut world);
        world.flush();
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.order_button).is_none());

        world.clear_trackers();
        crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
            facts
                .control_authority_snapshot
                .as_mut()
                .expect("authority snapshot exists")
                .summaries[0]
                .can_accept_controls = false;
        });
        refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        world.flush();
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.loop_button).is_some());
        assert!(
            world
                .entity(ids.loop_button)
                .get_ref::<bevy::ui::InteractionDisabled>()
                .expect("disabled marker reinserted")
                .is_changed()
        );
    }

    #[test]
    fn player_page_equivalent_write_guard_reapplies_same_snapshot_to_new_entity() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );

        sync_player_page(&mut world);
        world.flush();
        assert!(world.despawn(ids.title));
        let new_title = world.spawn(PlayerPageTitle).id();
        let new_play_icon = world.spawn(PlayerPagePlayPauseIconPlaying).id();
        world.entity_mut(ids.progress).remove::<PlayerPageProgressTotalMs>();
        world.entity_mut(ids.progress).remove::<SliderValue>();
        world.clear_trackers();

        sync_player_page(&mut world);
        world.flush();

        assert_eq!(**world.get::<Text>(new_title).expect("new title exists"), "Song A");
        assert_eq!(world.get::<Visibility>(new_play_icon), Some(&Visibility::Inherited));
        assert_eq!(
            world
                .get::<PlayerPageProgressTotalMs>(ids.progress)
                .map(|value| value.total_ms),
            Some(180_000)
        );
        assert_eq!(
            world.get::<SliderValue>(ids.progress).map(|value| value.0),
            Some(30_000.0 / 1_800.0)
        );
        world.clear_trackers();
        sync_player_page(&mut world);
        world.flush();
        assert!(
            !world
                .entity(new_title)
                .get_ref::<Text>()
                .expect("new title text")
                .is_changed(),
            "stable frame after reapplication should not rewrite the new entity"
        );
        assert!(
            !world
                .entity(new_play_icon)
                .get_ref::<Visibility>()
                .expect("restored visibility")
                .is_changed(),
            "stable frame after reapplication should not rewrite restored visibility"
        );
        assert!(
            !world
                .entity(ids.progress)
                .get_ref::<PlayerPageProgressTotalMs>()
                .expect("restored progress total")
                .is_changed(),
            "stable frame after reapplication should not rewrite restored progress total"
        );
        assert!(
            !world
                .entity(ids.progress)
                .get_ref::<SliderValue>()
                .expect("restored slider value")
                .is_changed(),
            "stable frame after reapplication should not rewrite restored slider value"
        );

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").expect("zone state exists");
                state.title = Some("Song B".to_string());
                state.artist = Some("Artist B".to_string());
                let position = state.playback_position.as_mut().expect("playback position exists");
                position.current_ms = 60_000;
                position.total_ms = 240_000;
            });
        }
        refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        world.flush();

        assert_eq!(**world.get::<Text>(new_title).expect("updated title exists"), "Song B");
        assert_eq!(
            **world.get::<Text>(ids.artist).expect("updated artist exists"),
            "Artist B"
        );
        assert_eq!(
            **world
                .get::<Text>(ids.current_time)
                .expect("updated current time exists"),
            "1:00"
        );
        assert_eq!(
            **world.get::<Text>(ids.total_time).expect("updated total time exists"),
            "4:00"
        );
        assert_eq!(
            world
                .get::<PlayerPageProgressTotalMs>(ids.progress)
                .map(|value| value.total_ms),
            Some(240_000)
        );
        assert_eq!(world.get::<SliderValue>(ids.progress).map(|value| value.0), Some(25.0));
    }

    // T2: actual navigation feedback -> page consumer, without executing IO.
    #[test]
    fn pending_navigation_retains_player_text_cover_and_palette() {
        use lianyin_share::structs::player_state::{PlaybackBackgroundIdentity, PlaybackSourceProjection};

        let (mut world, ids) = setup_world(
            Some(PlaybackState::Playing),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );
        let empty = world.spawn((super::sections::EmptyState, Node::default())).id();
        let lyrics = world.spawn((super::chrome::LyricsView, Node::default())).id();
        let progress = world
            .spawn((super::PlayerPageProgressSection, Visibility::Inherited))
            .id();
        let live_badge = world.spawn((super::PlayerPageLiveStatus, Visibility::Hidden)).id();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<super::scene::LiveCover>();
        let cover = world.spawn(super::PlayerPageCover).id();
        super::update_player_page_cover(
            &mut world,
            Some(super::cover::DecodedCover {
                cover: Image::default(),
                palette: Default::default(),
            }),
        );
        world.flush();
        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |facts| {
                let state = facts.states_by_zone.get_mut("zone-a").unwrap();
                state.music_id = Some(lianyin_share::structs::music::MusicId::new());
                state.cover_hash = Some("previous-cover".into());
            });
        }
        {
            let mut state = world.resource_mut::<PlayerPageCoverState>();
            state.owner = Some(cover);
            state.cover_hash = "previous-cover".into();
            state.loaded = true;
        }
        crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        let image = world.resource::<super::scene::LiveCover>().image.clone();
        let palette = world.resource::<super::scene::LiveCover>().palette;
        let guard = world.resource::<PlayerStateCache>().current_playback_guard().unwrap();
        let _task = crate::ui::playback_projection::selection_feedback::navigation_task(
            &mut world.commands(),
            guard,
            |_| async {
                Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                    zone_id: "zone-a".into(),
                })
            },
        );
        world.flush();
        sync_player_page(&mut world);
        world.flush();
        assert_eq!(world.get::<Text>(ids.title).unwrap().0, "Song A");
        assert_eq!(world.get::<Text>(ids.artist).unwrap().0, "Artist A");
        assert_eq!(world.resource::<super::scene::LiveCover>().image, image);
        assert_eq!(world.resource::<super::scene::LiveCover>().palette, palette);
        assert!(world.get::<bevy::prelude::ImageNode>(cover).is_some());
        let projection = world.resource::<CurrentZonePlaybackProjection>();
        assert_eq!(
            projection.snapshot().unwrap().playback_state,
            Some(PlaybackState::Buffering)
        );
        assert!(projection.snapshot().unwrap().music_id.is_none());
        let selection = projection.snapshot().unwrap().selection;
        let next_music = lianyin_share::structs::music::MusicId::new();
        let idle_source = PlaybackSourceProjection {
            background: PlaybackBackgroundIdentity::Idle,
            can_seek: false,
            live_program: None,
        };
        let publish = |world: &mut World, patch: PlayerState| {
            assert!(
                world
                    .resource_mut::<PlayerStateCache>()
                    .apply_player_state_change(&PlayerState {
                        zone_id: "zone-a".into(),
                        control_authority_revision: Some(1),
                        ..patch
                    })
            );
            refresh_current_zone_projection_resource(world);
            super::apply_player_page_pane_visibility(world, super::PlayerPagePane::Lyrics);
            sync_player_page(world);
            world.flush();
        };

        // A destination can be identified before the queue background is ready.
        publish(
            &mut world,
            PlayerState {
                selection,
                music_id: Some(next_music.clone()),
                playback_source: Some(idle_source.clone()),
                playback_state: Some(PlaybackState::Buffering),
                ..Default::default()
            },
        );
        assert_eq!(world.get::<Node>(empty).unwrap().display, Display::None);
        assert_eq!(world.get::<Node>(lyrics).unwrap().display, Display::Flex);
        assert_eq!(world.get::<Visibility>(progress), Some(&Visibility::Inherited));
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.progress).is_some());
        assert_eq!(world.get::<Text>(ids.title).unwrap().0, "Song A");
        assert_eq!(world.resource::<super::scene::LiveCover>().image, image);

        // Metadata can arrive before the new background is ready to play.
        publish(
            &mut world,
            PlayerState {
                selection,
                music_id: Some(next_music.clone()),
                playback_source: Some(PlaybackSourceProjection {
                    background: PlaybackBackgroundIdentity::Queue,
                    can_seek: false,
                    live_program: None,
                }),
                title: Some("Song B".into()),
                artist: Some("Artist B".into()),
                playback_state: Some(PlaybackState::Buffering),
                ..Default::default()
            },
        );
        assert_eq!(world.get::<Visibility>(live_badge), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(progress), Some(&Visibility::Inherited));
        assert_eq!(world.get::<Text>(ids.title).unwrap().0, "Song B");
        assert_eq!(world.get::<Text>(ids.artist).unwrap().0, "Artist B");
        assert_eq!(world.resource::<super::scene::LiveCover>().image, image);

        publish(
            &mut world,
            PlayerState {
                selection: selection.map(|selection| {
                    lianyin_share::structs::player_state::PlaybackSelectionProjection {
                        phase: lianyin_share::structs::player_state::PlaybackSelectionPhase::Adopted,
                        ..selection
                    }
                }),
                music_id: Some(next_music),
                playback_source: Some(PlaybackSourceProjection {
                    background: PlaybackBackgroundIdentity::Queue,
                    can_seek: true,
                    live_program: None,
                }),
                title: Some("Song B".into()),
                artist: Some("Artist B".into()),
                cover_hash: Some(String::new()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            },
        );
        assert_eq!(world.get::<Text>(ids.title).unwrap().0, "Song B");
        assert_eq!(world.get::<Text>(ids.artist).unwrap().0, "Artist B");
        assert!(
            world.resource::<super::scene::LiveCover>().image.is_none(),
            "a confirmed coverless track must clear the old cover"
        );

        publish(
            &mut world,
            PlayerState {
                playback_source: Some(idle_source),
                playback_state: Some(PlaybackState::Stopped),
                ..Default::default()
            },
        );
        assert_eq!(world.get::<Node>(empty).unwrap().display, Display::Flex);
    }

    #[test]
    fn player_cover_replacement_retains_display_until_success_or_terminal_failure() {
        let mut world = World::new();
        world.init_resource::<PlayerPageCoverState>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<super::scene::LiveCover>();
        let owner = world.spawn(super::PlayerPageCover).id();
        let decoded = || super::cover::DecodedCover {
            cover: Image::default(),
            palette: Default::default(),
        };
        super::update_player_page_cover(&mut world, Some(decoded()));
        world.flush();
        let previous = world.resource::<super::scene::LiveCover>().image.clone();
        super::request_player_page_cover(&mut world, "replacement".into(), false);
        world.flush();
        assert_eq!(
            world.resource::<super::scene::LiveCover>().image,
            previous,
            "an asynchronous replacement must not publish an empty frame"
        );
        let request = world.resource::<PlayerPageCoverState>().request;
        super::finish_player_page_cover(&mut world, "replacement".into(), owner, request, Some(decoded()));
        world.flush();
        assert_ne!(world.resource::<super::scene::LiveCover>().image, previous);
        super::request_player_page_cover(&mut world, "missing".into(), false);
        let request = world.resource::<PlayerPageCoverState>().request;
        super::finish_player_page_cover(&mut world, "missing".into(), owner, request, None);
        world.flush();
        assert!(
            world.resource::<super::scene::LiveCover>().image.is_none(),
            "a failed current replacement must not retain another track's artwork"
        );
    }

    #[test]
    fn player_cover_requests_reuse_binding_and_fence_completed_loads() {
        // T2: actual request admission and result consumer; bytes/OS IO are not run.
        #[derive(Resource, Default)]
        struct CoverTasks(usize);
        let mut app = App::new();
        app.init_resource::<PlayerPageCoverState>()
            .init_resource::<Assets<Image>>()
            .init_resource::<CoverTasks>()
            .add_observer(|_: On<AsyncTask>, mut tasks: ResMut<CoverTasks>| tasks.0 += 1);
        super::request_player_page_cover(app.world_mut(), "cover-a".into(), false);
        app.world_mut().flush();
        assert_eq!(app.world().resource::<CoverTasks>().0, 0, "no page means no decode");
        let owner = app.world_mut().spawn(super::PlayerPageCover).id();
        super::request_player_page_cover(app.world_mut(), "cover-a".into(), false);
        app.world_mut().flush();
        let first = app.world().resource::<PlayerPageCoverState>().request;
        super::request_player_page_cover(app.world_mut(), "cover-a".into(), false);
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CoverTasks>().0,
            1,
            "same pending cover is coalesced"
        );
        super::finish_player_page_cover(
            app.world_mut(),
            "cover-a".into(),
            owner,
            first,
            Some(super::cover::DecodedCover {
                cover: Image::default(),
                palette: Default::default(),
            }),
        );
        app.world_mut().flush();
        let image = app.world().get::<ImageNode>(owner).unwrap().image.clone();
        super::request_player_page_cover(app.world_mut(), "cover-a".into(), false);
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CoverTasks>().0,
            1,
            "same loaded cover is retained"
        );
        assert_eq!(app.world().get::<ImageNode>(owner).unwrap().image, image);
        super::request_player_page_cover(app.world_mut(), "cover-a".into(), true);
        app.world_mut().flush();
        let refresh = app.world().resource::<PlayerPageCoverState>().request;
        assert_ne!(first, refresh);
        super::finish_player_page_cover(app.world_mut(), "cover-a".into(), owner, first, None);
        assert!(
            app.world().resource::<PlayerPageCoverState>().pending,
            "older delivery cannot settle fresh retry"
        );
        super::finish_player_page_cover(app.world_mut(), "cover-a".into(), owner, refresh, None);
        assert!(!app.world().resource::<PlayerPageCoverState>().pending);
        super::request_player_page_cover(app.world_mut(), "cover-b".into(), false);
        app.world_mut().flush();
        assert_eq!(app.world().resource::<CoverTasks>().0, 3, "new content loads");
        app.world_mut().despawn(owner);
        super::request_player_page_cover(app.world_mut(), "cover-b".into(), false);
        app.world_mut().flush();
        assert_eq!(app.world().resource::<CoverTasks>().0, 3);
        let replacement = app.world_mut().spawn(super::PlayerPageCover).id();
        super::request_player_page_cover(app.world_mut(), "cover-b".into(), false);
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CoverTasks>().0,
            4,
            "new mounted target initializes"
        );
        assert_eq!(app.world().resource::<PlayerPageCoverState>().owner, Some(replacement));
    }

    #[test]
    fn player_page_missing_cover_retries_new_entry_with_same_hash() {
        let (mut world, _) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );
        world.init_resource::<CapturedPlayerPageTasks>();
        world.add_observer(capture_player_page_task);
        world.spawn(super::PlayerPageCover);
        for id in [41, 42] {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").unwrap();
                state.music_id = Some(uuid::Uuid::from_u128(id).into());
                state.cover_hash = Some("synthetic.same-cover".into());
            });
            drop(cache);
            refresh_current_zone_projection_resource(&mut world);
            sync_player_page(&mut world);
            world.flush();
            assert_eq!(
                world.resource_mut::<CapturedPlayerPageTasks>().0.drain(..).count(),
                1,
                "new entry must get a chance to repair the missing image"
            );
            let request = world.resource::<super::PlayerPageCoverState>().request;
            let owner = world.resource::<super::PlayerPageCoverState>().owner.unwrap();
            super::finish_player_page_cover(&mut world, "synthetic.same-cover".into(), owner, request, None);
        }
    }

    #[tokio::test]
    async fn zone_shared_control_media_player_page_reads_host_entry_for_both_cover_misses() {
        use lianyin_share::structs::{
            player_state::ZoneSyncSnapshot,
            query::PlayCursor,
            zone_control::{ZoneCapabilities, ZoneEntryRef, ZoneSharedSnapshot},
        };
        use uuid::Uuid;
        // T2: real page projection, task and generated Invoke. The invalid disk
        // key is rejected before any file read; the response substitutes IO only.
        let (mut world, _) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );
        world.init_resource::<CapturedPlayerPageTasks>();
        world.add_observer(capture_player_page_task);
        world.spawn(super::PlayerPageCover);
        world.add_observer(on_music_metadata_updated_for_player_page);
        let shared_id = lianyin_share::structs::music::MusicId::from(Uuid::from_u128(42));
        crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
            facts.states_by_zone.get_mut("zone-a").unwrap().music_id = Some(shared_id.clone());
        });
        refresh_current_zone_projection_resource(&mut world);
        world.trigger(MusicMetadataUpdated(
            vec![lianyin_share::structs::music::MusicMeta {
                id: shared_id.clone(),
                cover_hash: "synthetic.local-cover".into(),
                ..Default::default()
            }]
            .into(),
        ));
        world.flush();
        assert_eq!(
            world.resource_mut::<CapturedPlayerPageTasks>().0.len(),
            1,
            "local metadata still acquires local cover"
        );
        world.resource_mut::<CapturedPlayerPageTasks>().0.clear();
        let target = crate::zone_test_support::target("shared-room");
        let entry = ZoneEntryRef {
            target: target.clone(),
            queue_id: "host-queue".into(),
            entry_id: Uuid::from_u128(21).into(),
        };
        let mut snapshot = ZoneSharedSnapshot {
            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queue_metadata: None,
            target: target.clone(),
            host_runtime_epoch: Uuid::from_u128(5),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 7,
            playback_intent: PlaybackState::Playing,
            name: "Shared room".into(),
            player: PlayerState {
                zone_id: target.zone_id.clone(),
                music_id: Some(Uuid::from_u128(42).into()),
                music_list_id: Some(entry.queue_id.clone()),
                play_cursor: Some(PlayCursor::ExplicitEntry {
                    entry_id: entry.entry_id.clone(),
                }),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            },
            sync: ZoneSyncSnapshot {
                zone_id: target.zone_id.clone(),
                ..Default::default()
            },
            devices: Vec::new(),
            members: Vec::new(),
            overlay: None,
            caller_capabilities: ZoneCapabilities::default(),
            queues: Vec::new(),
            cleanup: Vec::new(),
        };
        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(
                    "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                        .parse()
                        .unwrap(),
                ),
                control_authority_revision: 2,
                authority: ZoneControlAuthorityState::Active { target: target.clone() },
                summaries: Vec::new(),
            });
            assert!(cache.begin_shared_observation(&target, 1));
        }
        for hash in ["", "synthetic.missing-cover"] {
            assert!(!lianyin_share::is_valid_cover_hash(hash), "fixture must not read disk");
            snapshot.snapshot_revision += 1;
            snapshot.player.cover_hash = Some(hash.into());
            assert!(
                world
                    .resource_mut::<PlayerStateCache>()
                    .apply_shared_snapshot(1, &snapshot)
            );
            refresh_current_zone_projection_resource(&mut world);
            sync_player_page(&mut world);
            world.flush();
            let mut task = world
                .resource_mut::<CapturedPlayerPageTasks>()
                .0
                .pop()
                .expect("cover acquisition");
            assert!(world.resource::<CapturedPlayerPageTasks>().0.is_empty());
            let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
            let request = task.0.take().unwrap()(InvokeSender { ivk_tx });
            let receive = async {
                let Ivk::EnsureZoneEntryCover(reply, params) =
                    tokio::time::timeout(std::time::Duration::from_secs(2), ivk_rx.recv())
                        .await
                        .expect("page must dispatch")
                        .expect("cover Invoke")
                else {
                    panic!("shared page must not query the local MusicId namespace");
                };
                assert_eq!(params.entry, entry);
                assert_eq!(params.expected_cover_hash, hash);
                reply
                    .send(Err(
                        lianyin_share::structs::zone_control::ZoneMediaError::SourceUnavailable.into(),
                    ))
                    .unwrap();
            };
            let (result, ()) = tokio::join!(request, receive);
            result.unwrap().apply(&mut world);
        }
        let before_hash = world.resource::<PlayerPageCoverState>().cover_hash.clone();
        let before_request = world.resource::<PlayerPageCoverState>().request;
        world.trigger(MusicMetadataUpdated(
            vec![lianyin_share::structs::music::MusicMeta {
                id: shared_id,
                title: "Local-only new title".into(),
                cover_hash: "synthetic.local-new-cover".into(),
                ..Default::default()
            }]
            .into(),
        ));
        world.flush();
        assert!(
            world.resource::<CapturedPlayerPageTasks>().0.is_empty(),
            "same-ID local metadata cannot request a cover for the shared entry"
        );
        assert_eq!(world.resource::<PlayerPageCoverState>().cover_hash, before_hash);
        assert_eq!(world.resource::<PlayerPageCoverState>().request, before_request);
    }

    #[test]
    fn player_page_rejects_remote_cover_download_for_stale_hash() {
        let mut world = World::default();
        world.insert_resource(PlayerPageCoverState {
            cover_hash: "old-cover".to_string(),
            ..Default::default()
        });
        let captured_hash = "old-cover".to_string();
        world.resource_mut::<PlayerPageCoverState>().cover_hash = "new-cover".to_string();

        let applied = update_player_page_cover_if_current(&mut world, &captured_hash, None);

        assert!(
            !applied,
            "late old cover must not replace current cover state after hash changes"
        );
    }

    #[test]
    fn sync_player_page_disables_mode_buttons_for_queue_pending_and_inflight() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );

        sync_player_page(&mut world);
        world.flush();
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.loop_button).is_some());
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.order_button).is_some());

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").expect("zone state exists");
                state.music_list_id = Some("queue-a".to_string());
                state.active_working_order = Some(QueueWorkingOrderSummary {
                    queue_id: "queue-a".to_string(),
                    state: WorkingOrderAuthorityState::Ready,
                    baseline_revision: 1,
                    ..Default::default()
                });
                cache.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                    control_authority_revision: 2,
                    authority: ZoneControlAuthorityState::Active {
                        target: crate::zone_test_support::target("zone-a".to_string()),
                    },
                    summaries: vec![ZoneAuthoritySummary {
                        zone_id: "zone-a".to_string(),
                        sync_state: ZoneSyncState::Disabled,
                        snapshot_version: Some(1),
                        can_accept_controls: true,
                        is_available: true,
                    }],
                });
            });
        }
        refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        world.flush();
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.loop_button).is_none());
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.order_button).is_none());

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").expect("zone state exists");
                state.active_working_order = Some(QueueWorkingOrderSummary {
                    queue_id: "queue-a".to_string(),
                    state: WorkingOrderAuthorityState::ShufflePending,
                    baseline_revision: 1,
                    ..Default::default()
                });
            });
        }
        refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        world.flush();
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.loop_button).is_none());
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.order_button).is_some());

        world.insert_resource(PlaybackModeInvokeGate {
            loop_in_flight: true,
            order_in_flight: true,
        });
        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").expect("zone state exists");
                state.active_working_order = Some(QueueWorkingOrderSummary {
                    queue_id: "queue-a".to_string(),
                    state: WorkingOrderAuthorityState::Ready,
                    baseline_revision: 1,
                    ..Default::default()
                });
            });
        }
        refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        world.flush();
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.loop_button).is_some());
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.order_button).is_some());
    }

    #[test]
    fn player_page_capabilities_respect_authority_summary_gate() {
        let (mut world, _ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );
        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |facts| {
                facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                    control_authority_revision: 2,
                    authority: ZoneControlAuthorityState::Active {
                        target: crate::zone_test_support::target("zone-a".to_string()),
                    },
                    summaries: vec![ZoneAuthoritySummary {
                        zone_id: "zone-a".to_string(),
                        sync_state: ZoneSyncState::Disabled,
                        snapshot_version: Some(1),
                        can_accept_controls: false,
                        is_available: true,
                    }],
                });
            });
        }
        let projection =
            world.resource::<crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection>();
        let cache = world.resource::<PlayerStateCache>();

        assert_eq!(
            player_page_capabilities(&cache, projection.zone_id()),
            Default::default()
        );
    }

    #[test]
    fn shared_zone_player_page_follows_transport_permission() {
        use lianyin_share::structs::{
            player_state::ZoneSyncSnapshot,
            zone_control::{ZoneCapabilities, ZoneClientMembership, ZoneQueues, ZoneSharedSnapshot, ZoneTarget},
        };
        use uuid::Uuid;
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );
        let local = crate::zone_test_support::target("room");
        let target = ZoneTarget {
            zone_id: local.zone_id.clone(),
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
        };
        let mut snapshot = ZoneSharedSnapshot {
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            target: target.clone(),
            host_runtime_epoch: Uuid::from_u128(20),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 7,
            playback_intent: PlaybackState::Paused,
            name: "Shared room".into(),
            player: PlayerState {
                zone_id: target.zone_id.clone(),
                music_list_id: Some("queue".into()),
                ..Default::default()
            },
            sync: ZoneSyncSnapshot {
                zone_id: target.zone_id.clone(),
                ..Default::default()
            },
            devices: Vec::new(),
            members: vec![ZoneClientMembership {
                endpoint_id: local.host_endpoint_id,
                relationship_epoch: 1,
                membership_id: Uuid::from_u128(21),
                capabilities: ZoneCapabilities::ALL,
            }],
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            queues: Vec::new(),
            cleanup: Vec::new(),
            queue_metadata: None,
        };
        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(local.host_endpoint_id),
                control_authority_revision: 3,
                authority: ZoneControlAuthorityState::Active { target: target.clone() },
                summaries: Vec::new(),
            });
            cache.begin_shared_observation(&target, 1);
            cache.apply_shared_snapshot(1, &snapshot);
        }
        refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        world.flush();
        assert!(
            world
                .get::<bevy::ui::InteractionDisabled>(ids.play_pause_button)
                .is_none()
        );
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.next_button).is_none());
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.progress).is_none());
        snapshot.snapshot_revision += 1;
        snapshot.caller_capabilities = ZoneCapabilities::default();
        world
            .resource_mut::<PlayerStateCache>()
            .apply_shared_snapshot(1, &snapshot);
        refresh_current_zone_projection_resource(&mut world);
        sync_player_page(&mut world);
        world.flush();
        assert!(
            world
                .get::<bevy::ui::InteractionDisabled>(ids.play_pause_button)
                .is_some()
        );
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.next_button).is_some());
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.progress).is_some());
    }

    #[test]
    fn player_page_hydrated_entry_skips_exact_playback_baseline() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        let generation = cache.begin_current_zone_hydration_fallback();
        assert!(cache.apply_player_state_hydration_fallback(
            generation,
            &PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(1),
                ..Default::default()
            },
        ));

        let mut app = player_page_entry_test_app(cache);
        let entity = app.world_mut().spawn_empty().id();
        on_player_enter(app.world_mut(), entity, &PageArgs::new());
        app.update();
        assert!(app.world().resource::<CapturedPlayerPageTasks>().0.is_empty());
    }

    #[test]
    fn sync_player_page_disables_mode_buttons_when_authority_summary_rejects_controls() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").expect("zone state exists");
                state.music_list_id = Some("queue-a".to_string());
                state.active_working_order = Some(QueueWorkingOrderSummary {
                    queue_id: "queue-a".to_string(),
                    state: WorkingOrderAuthorityState::Ready,
                    baseline_revision: 1,
                    ..Default::default()
                });
                cache.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                    control_authority_revision: 2,
                    authority: ZoneControlAuthorityState::Active {
                        target: crate::zone_test_support::target("zone-a".to_string()),
                    },
                    summaries: vec![ZoneAuthoritySummary {
                        zone_id: "zone-a".to_string(),
                        sync_state: ZoneSyncState::Disabled,
                        snapshot_version: Some(1),
                        can_accept_controls: false,
                        is_available: true,
                    }],
                });
            });
        }
        refresh_current_zone_projection_resource(&mut world);

        sync_player_page(&mut world);
        world.flush();

        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.loop_button).is_some());
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.order_button).is_some());
    }

    #[test]
    fn player_page_disables_transport_buttons_when_authority_is_not_writable() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |facts| {
                facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                    control_authority_revision: 2,
                    authority: ZoneControlAuthorityState::Active {
                        target: crate::zone_test_support::target("zone-a".to_string()),
                    },
                    summaries: vec![ZoneAuthoritySummary {
                        zone_id: "zone-a".to_string(),
                        sync_state: ZoneSyncState::Disabled,
                        snapshot_version: Some(1),
                        can_accept_controls: false,
                        is_available: true,
                    }],
                });
            });
        }
        refresh_current_zone_projection_resource(&mut world);

        sync_player_page(&mut world);
        world.flush();

        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.prev_button).is_some());
        assert!(
            world
                .get::<bevy::ui::InteractionDisabled>(ids.play_pause_button)
                .is_some()
        );
        assert!(world.get::<bevy::ui::InteractionDisabled>(ids.next_button).is_some());
    }

    #[test]
    fn sync_player_page_defaults_to_explicit_mode_defaults_when_fields_absent() {
        let (mut world, ids) = setup_world(
            Some(PlaybackState::Paused),
            PlaybackLoopMode::RepeatQueue,
            PlaybackOrderMode::Sequential,
        );

        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").expect("zone state exists");
                state.loop_mode = None;
                state.playback_order_mode = None;
            });
        }
        refresh_current_zone_projection_resource(&mut world);

        sync_player_page(&mut world);
        world.flush();

        assert_eq!(world.get::<Visibility>(ids.loop_off), Some(&Visibility::Hidden));
        assert_eq!(world.get::<Visibility>(ids.loop_repeat), Some(&Visibility::Inherited));
        assert_eq!(world.get::<Visibility>(ids.loop_one), Some(&Visibility::Hidden));
        assert_eq!(
            world.get::<Visibility>(ids.order_sequential),
            Some(&Visibility::Inherited)
        );
        assert_eq!(world.get::<Visibility>(ids.order_shuffle), Some(&Visibility::Hidden));
    }

    #[test]
    fn player_page_pane_defaults_to_cover() {
        assert_eq!(PlayerPagePaneState::default().active, PlayerPagePane::Cover);
    }

    #[test]
    fn player_system_bars_follow_resolved_appearance_and_restore_global_theme() {
        use crate::plugin::android_system_bars::{effective_theme_for_route, profile_for_theme};
        use lianyin_share::structs::settings::{PlayerLightMode, PlayerPreferences};
        use ui_widget::ThemeId;
        let mut app = player_layout_test_app();
        app.world_mut().spawn((
            Window {
                resolution: WindowResolution::new(1280, 720),
                ..Default::default()
            },
            PrimaryWindow,
        ));
        let root = named_entity(&mut app, "player_page");
        for (mode, luminance, dark_icons) in [
            (PlayerLightMode::Light, 0.1, true),
            (PlayerLightMode::Dark, 0.9, false),
            (PlayerLightMode::Auto, 0.9, true),
            (PlayerLightMode::Auto, 0.1, false),
        ] {
            let mut cover = super::scene::LiveCover::default();
            cover.palette.available = true;
            cover.palette.luminance = luminance;
            app.insert_resource(cover);
            app.insert_resource(super::preferences::Preferences::new(PlayerPreferences {
                light_mode: mode,
                ..Default::default()
            }));
            apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
            let resolved = app
                .world()
                .get::<super::PlayerAppearance>(root)
                .unwrap()
                .system_bar_theme();
            for global in [ThemeId::DarkFlat, ThemeId::LightFlat] {
                let local = effective_theme_for_route(global, Some(crate::router_setup::R_PLAYER), Some(resolved));
                let profile = profile_for_theme(local);
                assert_eq!(profile.use_dark_status_bar_icons, dark_icons);
                assert_eq!(profile.use_dark_navigation_bar_icons, dark_icons);
                assert_eq!(
                    effective_theme_for_route(global, Some(crate::router_setup::R_HOME), Some(resolved)),
                    global
                );
            }
        }
    }

    // T2: in-memory BSN assembly exercises the real pane/action ownership
    // seam. Styling/geometry is validated in the existing GUI fixture instead.
    #[test]
    fn lyrics_toggle_preserves_content_and_like_action_across_layouts() {
        use super::{chrome, sections};
        let mut app = player_layout_test_app();
        app.add_observer(chrome::on_action);
        let root = named_entity(&mut app, "player_page");
        let frame = app
            .world_mut()
            .query_filtered::<Entity, With<PlayerPageCoverFrame>>()
            .single(app.world())
            .unwrap();
        let layer = app
            .world_mut()
            .query_filtered::<Entity, With<sections::CoverLayer>>()
            .single(app.world())
            .unwrap();
        let lyrics = named_entity(&mut app, "player-lyrics-view");
        let follow = named_entity(&mut app, "player-lyrics-follow");
        let back = named_entity(&mut app, "player-return-cover");
        assert_eq!(
            app.world().get::<ChildOf>(follow).unwrap().parent(),
            app.world().get::<ChildOf>(back).unwrap().parent(),
        );
        let like = named_entity(&mut app, "player-like");
        let repeat = named_entity(&mut app, "player-loop");
        let order = named_entity(&mut app, "player-order");
        let transport = app.world().get::<ChildOf>(repeat).unwrap().parent();
        let left = named_entity(&mut app, "player_page_track_actions_section");
        let zone = named_entity(&mut app, "player-region");
        let right = app.world().get::<ChildOf>(zone).unwrap().parent();
        let auxiliary = app
            .world_mut()
            .query_filtered::<Entity, With<chrome::AuxiliaryRow>>()
            .single(app.world())
            .unwrap();
        let window = app
            .world_mut()
            .spawn((
                Window {
                    resolution: WindowResolution::new(1280, 720),
                    ..Default::default()
                },
                PrimaryWindow,
            ))
            .id();
        for (width, stale_width, track_parent, output_parent, auxiliary_display) in [
            (1280, 390.0, left, right, Display::None),
            (390, 1280.0, auxiliary, auxiliary, Display::Flex),
            (1280, 390.0, left, right, Display::None),
        ] {
            app.world_mut()
                .get_mut::<Window>(window)
                .unwrap()
                .resolution
                .set(width as f32, 844.0);
            // A native resize updates the render target before the next UI
            // layout. Keep the real page's measured geometry one frame behind.
            let stale_size = bevy::math::Vec2::new(stale_width, 844.0);
            app.world_mut().entity_mut(root).insert(bevy::ui::ComputedNode {
                size: stale_size,
                unrounded_size: stale_size,
                inverse_scale_factor: 1.0,
                ..Default::default()
            });
            let show = named_entity(&mut app, "player-show-lyrics");
            app.world_mut().trigger(ui_widget::TapActivate { entity: show });
            apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Lyrics);
            assert_eq!(
                app.world().resource::<PlayerPagePaneState>().active,
                PlayerPagePane::Lyrics
            );
            assert_eq!(app.world().get::<Visibility>(layer), Some(&Visibility::Hidden));
            assert_eq!(app.world().get::<Node>(lyrics).unwrap().display, Display::Flex);
            assert!(app.world().get::<bevy::ui::InteractionDisabled>(show).is_some());
            assert_eq!(app.world().get::<ChildOf>(like).unwrap().parent(), track_parent);
            assert_eq!(app.world().get::<ChildOf>(zone).unwrap().parent(), output_parent);
            assert_eq!(app.world().get::<Node>(auxiliary).unwrap().display, auxiliary_display);
            let transport_children = app.world().get::<Children>(transport).unwrap();
            assert_eq!(transport_children.first(), Some(&repeat));
            assert_eq!(transport_children.last(), Some(&order));
            for entity in [root, frame, like] {
                assert!(app.world().get_entity(entity).is_ok());
            }
            app.world_mut().trigger(ui_widget::TapActivate { entity: back });
            apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Cover);
            assert_eq!(
                app.world().resource::<PlayerPagePaneState>().active,
                PlayerPagePane::Cover
            );
            assert_eq!(app.world().get::<Visibility>(layer), Some(&Visibility::Inherited));
            assert_eq!(app.world().get::<Node>(lyrics).unwrap().display, Display::None);
            assert!(
                app.world()
                    .get::<bevy::input_focus::tab_navigation::TabNavigationDisabled>(lyrics)
                    .unwrap()
                    .0
            );
            assert!(app.world().get::<bevy::ui::InteractionDisabled>(show).is_none());
        }
    }

    #[test]
    fn player_page_pane_equivalent_frame_preserves_change_ticks() {
        use bevy_flair::prelude::InlineStyle;
        let mut app = player_layout_test_app();
        app.world_mut().spawn((
            Window {
                resolution: WindowResolution::new(1280, 720),
                ..Default::default()
            },
            PrimaryWindow,
        ));
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Lyrics);
        let root = named_entity(&mut app, "player_page");
        let lyrics = named_entity(&mut app, "player-lyrics-view");
        let like = named_entity(&mut app, "player-like");
        let layer = app
            .world_mut()
            .query_filtered::<Entity, With<super::sections::CoverLayer>>()
            .single(app.world())
            .unwrap();
        app.world_mut().clear_trackers();
        apply_player_page_pane_visibility(app.world_mut(), PlayerPagePane::Lyrics);
        assert!(!app.world().entity(root).get_ref::<InlineStyle>().unwrap().is_changed());
        assert!(!app.world().entity(lyrics).get_ref::<Node>().unwrap().is_changed());
        assert!(!app.world().entity(layer).get_ref::<Visibility>().unwrap().is_changed());
        assert!(!app.world().entity(like).get_ref::<ChildOf>().unwrap().is_changed());
    }
}
