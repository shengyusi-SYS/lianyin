//! Clear foreground controls. Native widgets own input; the existing player
//! projection, gestures and command observers remain the business owners.
use super::*;
use crate::plugin::svg_icon::SvgIconsArc;
use crate::ui::widget::audio_overlay;
use crate::ui::widget::control_bar::{CtrlLoopMode, CtrlNext, CtrlOrderMode, CtrlPlay, CtrlPrev};
use bevy_flair::prelude::*;
use bevy_resvg::prelude::UiSvg;
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ButtonKind, SliderOptions},
};

#[derive(Component, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    #[default]
    Collapse,
    Cover,
    Lyrics,
    Appearance,
    Queue,
    Zone,
    Volume,
}
#[derive(Component, Default, Clone)]
pub(super) struct AuxiliaryLeft;
#[derive(Component, Default, Clone)]
pub(super) struct AuxiliaryRight;
#[derive(Component, Default, Clone)]
pub(super) struct AuxiliaryRow;
#[derive(Component, Default, Clone)]
pub(super) struct ConsoleRow;
#[derive(Component, Default, Clone)]
pub(super) struct Dock;
#[derive(Component, Default, Clone)]
pub(super) struct CurrentLyric;
#[derive(Component, Default, Clone)]
pub(super) struct NextLyric;
#[derive(Component, Default, Clone)]
pub(super) struct TrackMeta;
#[derive(Component, Default, Clone)]
pub(super) struct Thumbnail;
#[derive(Component, Default, Clone)]
pub(super) struct LockupTitle;
#[derive(Component, Default, Clone)]
pub(super) struct LockupArtist;
#[derive(Component, Default, Clone)]
pub(super) struct LyricsView;

/// Thin request boundary for the page's appearance and business panel hosts.
#[derive(Event, Clone, Copy, Debug)]
pub(super) struct PanelRequested {
    pub opener: Entity,
    pub action: Action,
}

pub(super) fn on_action(
    event: On<TapActivate>,
    actions: Query<(Entity, &Action)>,
    parents: Query<&ChildOf>,
    roots: Query<(), With<PlayerPageRoot>>,
    mut focus: Option<ResMut<bevy::input_focus::InputFocus>>,
    focus_visible: Option<Res<bevy::input_focus::InputFocusVisible>>,
    mut commands: Commands,
    mut pane: ResMut<PlayerPagePaneState>,
    mut lyrics_state: Option<ResMut<lyrics::PlayerLyricsState>>,
    lyrics_viewports: Query<Entity, With<lyrics::PlayerLyricsViewport>>,
) {
    let Ok((_, action)) = actions.get(event.entity) else {
        return;
    };
    if let Some(destination) = match action {
        Action::Cover => Some(Action::Lyrics),
        Action::Lyrics => Some(Action::Cover),
        _ => None,
    } && let Some((entity, _)) = actions.iter().find(|(entity, action)| {
        **action == destination
            && parents.iter_ancestors(*entity).find(|root| roots.contains(*root))
                == parents.iter_ancestors(event.entity).find(|root| roots.contains(*root))
    }) && let Some(focus) = focus.as_mut()
        && focus.get() == Some(event.entity)
    {
        let cause = if focus_visible.as_ref().is_some_and(|v| v.0) {
            bevy::input_focus::FocusCause::Navigated
        } else {
            bevy::input_focus::FocusCause::Pressed
        };
        focus.set(entity, cause);
    }
    match action {
        Action::Collapse => {
            commands.queue(|world: &mut World| {
                crate::plugin::back_navigation::handle_back_now(world);
            });
        }
        Action::Cover => pane.active = PlayerPagePane::Cover,
        Action::Lyrics => {
            if pane.active != PlayerPagePane::Lyrics {
                pane.active = PlayerPagePane::Lyrics;
                if let Some(state) = lyrics_state.as_mut() {
                    state.follow_on_open();
                }
                if let Ok(entity) = lyrics_viewports.single() {
                    commands.trigger(ui_widget::StopScroll { entity });
                }
            }
        }
        action => {
            commands.trigger(PanelRequested {
                opener: event.entity,
                action: *action,
            });
        }
    }
}

pub(super) fn icon(svg: UiSvg) -> impl Scene {
    bsn! { @ds::svg_icon(svg) ClassList::new("player-icon") }
}
pub(super) fn action(svg: UiSvg, key: &str, name: &str, action: Action, i18n: &I18n) -> impl Scene {
    let label = i18n.t(key);
    let name = Name::new(name.to_owned());
    bsn! { @ds::icon_button(label, bsn_list! { @icon(svg) }, ButtonKind::Ghost) name action }
}

pub(super) fn header(icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    bsn! {
        PlayerPageHeader Name::new("player_page_header") Node::default() ClassList::new("player-header")
        Children [
            Node::default() ClassList::new("player-heading") Children [
                @action(icons.chevron_down(), "player-collapse", "player-collapse", Action::Collapse, i18n)
                -- Text({i18n.t("app-name")}) ClassList::new("player-brand") Pickable::IGNORE
            ]
            -- ~{audio_overlay::Surface::Header}
            -- Node::default() ClassList::new("player-heading") Children [
                @action(icons.sliders_horizontal(), "player-appearance", "player-appearance", Action::Appearance, i18n)
            ]
        ]
    }
}

pub(super) fn cover() -> impl Scene {
    bsn! {
        PlayerPageCoverSection Name::new("player_page_cover_section") Node::default() ClassList::new("player-cover-section")
        Children [
            PlayerPageCoverFrame Node::default() ClassList::new("player-cover-frame")
            Children [
                PlayerPageCover Node::default() ClassList::new("player-cover-slot")
            ]
        ]
    }
}

pub(super) fn identity(icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    let arrow = icons.chevron_right();
    let path = crate::ui::widget::zone_members::audio_path::entry(None, icons, i18n);
    let mut accessibility = accesskit::Node::new(accesskit::Role::Button);
    accessibility.set_label(i18n.t("player-show-lyrics"));
    bsn! {
        PlayerPageTrackInfoSection Name::new("player_page_track_info") Node::default() ClassList::new("player-track-copy")
        Children [
            Node::default() ClassList::new("player-title-clip") Children [
                PlayerPageTitle lyrics::Typeface::Title Text({i18n.t("app-name")}) ClassList::new("player-title")
                TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
            ]
            -- Node::default() ClassList::new("player-artist-clip") Children [
                PlayerPageArtist Text::default() ClassList::new("player-artist")
                TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
            ]
            -- Node::default() ClassList::new("player-meta") Children [
                ~{ui_widget::text_clip_node()} Children [
                    TrackMeta Text::default() ClassList::new("player-album") TextLayout::no_wrap()
                ]
                -- @path
            ]
            -- bevy::ui_widgets::Button bevy::picking::hover::Hovered::default()
            bevy::input_focus::tab_navigation::TabIndex(0) Action::Lyrics
            Node::default() ClassList::new("player-now-lyric") Name::new("player-show-lyrics")
            bevy::a11y::AccessibilityNode(accessibility)
            Children [
                Node::default() ClassList::new("player-now-dot") Pickable::IGNORE
                -- Node::default() ClassList::new("player-now-copy") Pickable::IGNORE Children [
                    Node::default() ClassList::new("player-now-line") Pickable::IGNORE Children [
                        CurrentLyric lyrics::Typeface::Lyrics Text::default() TextLayout::no_wrap() ClassList::new("player-now-text") Pickable::IGNORE
                    ]
                    -- Node::default() ClassList::new("player-now-line") Pickable::IGNORE Children [
                        NextLyric lyrics::Typeface::Lyrics Text::default() TextLayout::no_wrap() ClassList::new("player-next-text") Pickable::IGNORE
                    ]
                ]
                -- @ds::svg_icon(arrow) Node::default() ClassList::new("player-now-arrow") Pickable::IGNORE
            ]
        ]
    }
}

fn transport(icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    let label = |key: &str| i18n.t(key);
    let svg_arrows_up_from_line = icons.arrows_up_from_line();
    let svg_shuffle = icons.shuffle();
    let svg_play = icons.play();
    let svg_pause = icons.pause();
    let svg_playback_loading_ring = icons.playback_loading_ring();
    let svg_menu = icons.menu();
    let svg_repeat = icons.repeat();
    let svg_repeat_one = icons.repeat_one();
    bsn! {
        PlayerPageTransportControls Node::default() ClassList::new("player-transport")
        Children [
            @ds::icon_button(label("player-loop"), (), ButtonKind::Ghost)
            PlayerPageLoopButton ~{shortcuts::Binding(KeyCode::KeyR)} Name::new("player-loop")
            on(|_:On<TapActivate>, mut commands:Commands| {commands.trigger(CtrlLoopMode);})
            Children [
                PlayerPageLoopIconOff @ds::svg_icon(svg_menu) Node::default() ClassList::new("player-icon-stack") Pickable::IGNORE Visibility::Hidden
                -- PlayerPageLoopIconRepeat @ds::svg_icon(svg_repeat) Node::default() ClassList::new("player-icon-stack player-mode-on") Pickable::IGNORE
                -- PlayerPageLoopIconOne @ds::svg_icon(svg_repeat_one) Node::default() ClassList::new("player-icon-stack player-mode-on") Pickable::IGNORE Visibility::Hidden
            ]
            -- Node::default() ClassList::new("player-main-controls") Children [
                @ds::icon_button(label("player-previous"), bsn_list! { @icon(icons.skip_back()) }, ButtonKind::Ghost)
                PlayerPagePrevButton ~{shortcuts::Binding(KeyCode::KeyP)} Name::new("player-previous")
                on(|_:On<TapActivate>, mut commands:Commands| {commands.trigger(CtrlPrev);})
                -- @ds::icon_button(label("player-play-pause"), (), ButtonKind::Primary)
                PlayerPagePlayPauseButton ~{shortcuts::Binding(KeyCode::Space)} Name::new("player-play-pause") ClassList::new("button icon-button player-play")
                on(|_:On<TapActivate>, mut commands:Commands| {commands.trigger(CtrlPlay);})
                Children [
                    PlayerPagePlayPauseIconPlaying @ds::svg_icon(svg_play) Node::default() ClassList::new("player-icon-stack") Pickable::IGNORE
                    -- PlayerPagePlayPauseIconPaused @ds::svg_icon(svg_pause) Node::default() ClassList::new("player-icon-stack") Pickable::IGNORE Visibility::Hidden
                    -- PlayerPagePlayPauseLoading @ds::svg_icon(svg_playback_loading_ring) Node::default()
                    ClassList::new("player-icon-stack player-loading") Pickable::IGNORE Visibility::Hidden
                    ui_widget::SpinnerSpeed({std::f32::consts::TAU / 1.4}) UiTransform::default()
                ]
                -- @ds::icon_button(label("player-next"), bsn_list! { @icon(icons.skip_forward()) }, ButtonKind::Ghost)
                PlayerPageNextButton ~{shortcuts::Binding(KeyCode::KeyN)} Name::new("player-next")
                on(|_:On<TapActivate>, mut commands:Commands| {commands.trigger(CtrlNext);})
            ]
            -- @ds::icon_button(label("player-order"), (), ButtonKind::Ghost)
            PlayerPageOrderButton ~{shortcuts::Binding(KeyCode::KeyM)} Name::new("player-order")
            on(|_:On<TapActivate>, mut commands:Commands| {commands.trigger(CtrlOrderMode);})
            Children [
                PlayerPageOrderIconSequential @ds::svg_icon(svg_arrows_up_from_line) Node::default() ClassList::new("player-icon-stack") Pickable::IGNORE
                -- PlayerPageOrderIconShuffle @ds::svg_icon(svg_shuffle) Node::default() ClassList::new("player-icon-stack player-mode-on") Pickable::IGNORE Visibility::Hidden
            ]
        ]
    }
}

pub(super) fn footer(icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    use crate::plugin::safe_area::ToastAnchor;

    let options = SliderOptions {
        label: i18n.t("player-progress"),
        step: 0.5,
        precision: 2,
    };
    let svg_heart = icons.heart();
    let svg_heart_filled = icons.heart_filled();
    let live_status = i18n.t("player-live-status");
    bsn! {
        PlayerPageControls Name::new("player_page_bottom_content") Node::default() ClassList::new("player-footer")
        Children [
            Dock ~{ToastAnchor::Player} Node::default() ClassList::new("player-dock") Name::new("player-dock")
            Children [
                PlayerPageProgressSection Node::default() Visibility::Inherited ClassList::new("player-timeline")
                Children [
                    PlayerPageCurrentTime Text::new("0:00") ClassList::new("player-time")
                    -- @ds::slider_with_options(0.0,0.0,100.0,options)
                    PlayerPageProgress PlayerPageProgressTotalMs {total_ms:0} bevy::ui::RelativeCursorPosition::default()
                    Name::new("player-progress")
                    -- PlayerPageTotalTime Text::new("0:00") ClassList::new("player-time player-time-total")
                ]
                -- PlayerPageLiveStatus Node::default() Visibility::Hidden Pickable::IGNORE
                ClassList::new("player-live-status")
                Text::new(live_status) TextLayout::justify(Justify::Center)
                -- ConsoleRow Node::default() ClassList::new("player-console-row")
                Children [
                    AuxiliaryLeft PlayerPageActions Name::new("player_page_track_actions_section") Node::default() ClassList::new("player-track-actions") Children [
                        @ds::icon_button(i18n.t("player-like"), (), ButtonKind::Ghost)
                        PlayerPageLikeButton ~{shortcuts::Binding(KeyCode::KeyL)} like::CurrentMusicLikeButton Name::new("player-like")
                        Children [
                            like::CurrentMusicLikeIconOutline @ds::svg_icon(svg_heart) Node::default() ClassList::new("player-icon-stack") Pickable::IGNORE
                            -- like::CurrentMusicLikeIconFilled @ds::svg_icon(svg_heart_filled) Node::default() ClassList::new("player-icon-stack player-mode-on") Pickable::IGNORE Visibility::Hidden
                        ]
                        -- @action(icons.list_music(),"player-queue","player-queue",Action::Queue,i18n)
                    ]
                    -- @transport(icons,i18n)
                    -- AuxiliaryRight Node::default() ClassList::new("player-output-actions") Children [
                        @action(icons.playback_zone(),"player-region","player-region",Action::Zone,i18n)
                        -- @action(icons.volume_2(),"player-volume","player-volume",Action::Volume,i18n)
                        -- @more::menu(icons,i18n)
                    ]
                ]
            ]
            // One flexible gap inside the left group, one here, two on the right.
            // Reparenting the groups keeps anchors and keyboard focus stable on rotation.
            -- AuxiliaryRow Node::default() ClassList::new("player-auxiliary")
            Children [ Node { flex_grow:1.0 } Pickable::IGNORE ]
        ]
    }
}

/// Additional clear copy consumes the same projection/cursor as the sea.
pub(super) fn sync_content(
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    lyrics: Res<lyrics::PlayerLyricsState>,
    cover: Res<scene::LiveCover>,
    i18n: Option<Res<I18n>>,
    mut fallback: Local<(&'static str, String)>,
    mut texts: Query<
        (
            &mut Text,
            Has<CurrentLyric>,
            Has<NextLyric>,
            Has<LockupTitle>,
            Has<LockupArtist>,
        ),
        Or<(
            With<CurrentLyric>,
            With<NextLyric>,
            With<LockupTitle>,
            With<LockupArtist>,
            With<TrackMeta>,
        )>,
    >,
    mut thumbnails: Query<&mut ImageNode, With<Thumbnail>>,
) {
    let [current_lyric, next_lyric] = match lyrics.cover_preview() {
        lyrics::CoverLyricsPreview::Lines(lines) => lines,
        lyrics::CoverLyricsPreview::Status(key) => {
            if fallback.0 != key || i18n.as_ref().is_some_and(|i| i.is_changed()) {
                *fallback = (key, i18n.as_ref().map(|i| i.t(key)).unwrap_or_default());
            }
            [fallback.1.as_str(), ""]
        }
    };
    let empty = CurrentZonePlaybackProjection::default();
    let projection = projection.as_deref().unwrap_or(&empty);
    let displayed = projection.displayed_snapshot();
    let album = displayed.and_then(|s| s.album.as_deref());
    for (mut text, current, next, title, artist) in &mut texts {
        let value = if current {
            current_lyric
        } else if next {
            next_lyric
        } else if title {
            projection.title_text()
        } else if artist {
            projection.artist_text()
        } else {
            album.unwrap_or_default()
        };
        if text.0 != value {
            text.0.clear();
            text.0.push_str(value);
        }
    }
    for mut image in &mut thumbnails {
        if let Some(handle) = &cover.image {
            if image.image != *handle {
                image.image = handle.clone();
            }
        } else if image.image != Handle::default() {
            image.image = Handle::default();
        }
        let alpha = if cover.image.is_some() { 1.0 } else { 0.0 };
        if image.color.alpha() != alpha {
            image.color.set_alpha(alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_projection_initializes_new_text_and_restores_missing_image_without_idle_writes() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<lyrics::PlayerLyricsState>();
        world.init_resource::<scene::LiveCover>();
        world.insert_resource(crate::i18n::build_i18n("en"));
        let current = world.spawn((Text::new("stale"), CurrentLyric)).id();
        let next = world.spawn((Text::new("stale"), NextLyric)).id();
        let image = world
            .spawn((
                ImageNode {
                    color: Color::WHITE,
                    ..default()
                },
                Thumbnail,
            ))
            .id();
        world.run_system_once(sync_content).unwrap();
        assert!(!world.get::<Text>(current).unwrap().0.is_empty());
        assert_eq!(world.get::<Text>(next).unwrap().0, "");
        assert_eq!(world.get::<ImageNode>(image).unwrap().color.alpha(), 0.0);
        world.clear_trackers();
        world.run_system_once(sync_content).unwrap();
        assert!(!world.entity(current).get_ref::<Text>().unwrap().is_changed());
        assert!(!world.entity(image).get_ref::<ImageNode>().unwrap().is_changed());
        let fresh = world.spawn((Text::new("new node"), NextLyric)).id();
        world.run_system_once(sync_content).unwrap();
        assert_eq!(world.get::<Text>(fresh).unwrap().0, "");
    }
}

#[derive(Component)]
pub(super) struct ProgressHint;

pub(super) fn mount_progress_hint(event: On<Add<PlayerPageProgress>>, mut commands: Commands) {
    commands.spawn((
        ProgressHint,
        ChildOf(event.event_target()),
        Pickable::IGNORE,
        bevy::ui::OverrideClip,
        Visibility::Hidden,
        Text::default(),
        TextLayout::new(Justify::Center, bevy::text::LineBreak::NoWrap),
        ClassList::new("player-progress-hint"),
        Node {
            position_type: PositionType::Absolute,
            bottom: percent(100),
            ..default()
        },
    ));
}

pub(super) fn sync_progress_hint(
    sliders: Query<
        (
            &bevy::ui::RelativeCursorPosition,
            &SliderValue,
            &PlayerPageProgressTotalMs,
            Has<PlayerPageProgressDragging>,
            Option<&PlaybackSeekGesture>,
            Has<bevy::ui::InteractionDisabled>,
        ),
        With<PlayerPageProgress>,
    >,
    mut hints: Query<(&ChildOf, &mut Node, &mut Visibility, &mut Text), With<ProgressHint>>,
    cache: Res<PlayerStateCache>,
    mut label: Local<PlaybackTimeLabel>,
    mut commands: Commands,
) {
    for (parent, mut node, mut visibility, mut text) in &mut hints {
        let slider = parent.parent();
        let Ok((cursor, value, total, dragging, gesture, disabled)) = sliders.get(slider) else {
            continue;
        };
        let stale = dragging && gesture.is_none_or(|gesture| !gesture.is_current(&cache));
        if stale {
            commands.queue(move |world: &mut World| {
                ds::cancel_slider_interaction(world, slider);
            });
        }
        let fraction = if stale || disabled || total.total_ms == 0 {
            None
        } else if dragging {
            Some(value.0 / 100.0)
        } else if cursor.cursor_over {
            cursor.normalized.map(|point| point.x + 0.5)
        } else {
            None
        };
        let Some(fraction) = fraction else {
            visibility.set_if_neq(Visibility::Hidden);
            continue;
        };
        let fraction = fraction.clamp(0.0, 1.0);
        visibility.set_if_neq(Visibility::Inherited);
        let left = percent(fraction * 100.0);
        if node.left != left {
            node.left = left;
        }
        label.update((fraction as f64 * total.total_ms as f64) as u64);
        if text.0 != label.text {
            text.0.clone_from(&label.text);
        }
    }
}

/// Shared final events cover drag release, track activation and keyboard steps.
/// Pointer gestures retain their original entry/authority guard; keyboard steps capture
/// the same guard at activation. No second playback position clock is added.
pub(super) fn on_progress_commit(
    event: On<ValueChange<f32>>,
    sliders: Query<
        (
            &PlayerPageProgressTotalMs,
            Option<&PlaybackSeekGesture>,
            Has<PlayerPageProgressDragging>,
            Has<bevy::ui::InteractionDisabled>,
        ),
        (With<PlayerPageProgress>, With<ds::DesignSlider>),
    >,
    cache: Res<PlayerStateCache>,
    projection: Res<CurrentZonePlaybackProjection>,
    mut clock: ResMut<PlaybackDisplayClock>,
    time: Res<Time<Real>>,
    mut commands: Commands,
) {
    let Ok((total, gesture, dragging, disabled)) = sliders.get(event.event_target()) else {
        return;
    };
    if !event.is_final {
        // Snap starts with a preview before DragStart (and may never drag).
        // Keep the entry displayed at that point until the pointer terminates.
        if !dragging && !disabled {
            commands.entity(event.source).insert(PlayerPageProgressDragging);
            if let Some(gesture) = PlaybackSeekGesture::capture(&cache, total.total_ms) {
                commands.entity(event.source).insert(gesture);
            }
        }
        return;
    }
    commands
        .entity(event.event_target())
        .remove::<(PlayerPageProgressDragging, PlaybackSeekGesture)>();
    if disabled {
        return;
    }
    let captured;
    let gesture = if dragging {
        gesture
    } else {
        captured = PlaybackSeekGesture::capture(&cache, total.total_ms);
        captured.as_ref()
    };
    super::commit_player_seek(
        &mut commands,
        &projection,
        &cache,
        &mut clock,
        &time,
        gesture,
        event.value,
    );
}

pub(super) fn on_progress_interaction_end(
    event: On<ds::SliderInteractionEnd>,
    sliders: Query<(), With<PlayerPageProgress>>,
    mut commands: Commands,
) {
    if sliders.contains(event.entity) {
        commands
            .entity(event.entity)
            .remove::<(PlayerPageProgressDragging, PlaybackSeekGesture)>();
    }
}
