//! One retained playback surface for the stacked and inline shell layouts.
//! Track gestures, seek and navigation each own their own pointer target.

use crate::router_setup::PageArgs;
use crate::router_setup::*;
use crate::ui::view::player::{OrdinaryZoneAnchor, request_zone_panel};
use crate::ui::widget::audio_overlay;
use bevy::{prelude::*, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use bevy_resvg::prelude::UiSvg;
use ui_widget::design_system::{self as ds, ButtonKind, SliderOptions};
use ui_widget::{TapActivate, ThemeBackgroundColor, ThemeTextColor, tokens};

use crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY;
use crate::router_setup::R_PLAYER;

use super::{
    CtrlNext, CtrlPlay, CtrlPrev, UiControlBar, UiControlBarArtist, UiControlBarCover, UiControlBarMarker,
    UiControlBarPlayBtn, UiControlBarPlayBtnLoading, UiControlBarPlayBtnPaused, UiControlBarPlayBtnPlaying,
    UiControlBarProgress, UiControlBarProgressRow, UiControlBarProgressTotalMs, UiControlBarTitle, UiZoneId,
};

// ─── Components ─────────────────────────────────────────────────────────────

/// 滑动切歌区域（包裹 cover + track_info）
#[derive(Component)]
struct SwipeArea;

#[derive(Component, Default)]
struct SwipeGestureState {
    horizontal: Option<bool>,
    input: Option<(bevy::picking::pointer::PointerId, bevy::picking::pointer::PointerButton)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwipeIntent {
    None,
    Prev,
    Next,
}

// ─── Constants ──────────────────────────────────────────────────────────────

/// 触发切歌的最小水平距离（逻辑像素）
const SWIPE_THRESHOLD_PX: f32 = 50.0;
/// 视觉偏移的最大值（clamp 范围）
const SWIPE_MAX_OFFSET_PX: f32 = 60.0;
/// 水平/垂直位移比 > 此值时判定为水平滑动
const SWIPE_VERTICAL_LOCK_RATIO: f32 = 1.5;

// ─── Builder ────────────────────────────────────────────────────────────────

pub(crate) fn build_control_bar(icons: &crate::plugin::svg_icon::SvgIconsArc, i18n: &crate::i18n::I18n) -> impl Bundle {
    let cover = (
        UiControlBarCover,
        UiControlBarMarker,
        UiZoneId(String::new()),
        Node {
            width: Val::Px(40.0),
            height: Val::Px(40.0),
            flex_shrink: 0.0,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            border_radius: BorderRadius::all(Val::Px(8.0)),
            ..default()
        },
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        children![(
            crate::ui::widget::playback_cover::PlaybackCoverPlaceholder,
            icons.music(),
            Node {
                width: Val::Px(20.0),
                height: Val::Px(20.0),
                ..default()
            },
            ThemeTextColor(tokens::TEXT_MUTED),
            Visibility::Visible,
        )],
    );

    let title = (
        UiControlBarTitle,
        ClassList::new("background-label"),
        UiControlBarMarker,
        UiZoneId(String::new()),
        Text::new(i18n.t("app-name")),
        TextLayout::linebreak(LineBreak::NoWrap),
        ui_widget::font_styles::ui_text_font(13.0).with_font_weight(FontWeight::SEMIBOLD),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    );

    let artist = (
        UiControlBarArtist,
        ClassList::new("background-label"),
        UiControlBarMarker,
        UiZoneId(String::new()),
        Text::new(i18n.t(PLAYBACK_FALLBACK_ARTIST_KEY)),
        TextLayout::linebreak(LineBreak::NoWrap),
        TextFont {
            font_size: bevy::text::FontSize::Px(12.0),
            ..default()
        },
        ThemeTextColor(tokens::TEXT_SECONDARY),
    );

    let track_info = (
        Name::new("control_bar_track"),
        Node {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::Percent(0.0),
            min_width: Val::Px(0.0),
            row_gap: Val::Px(2.0),
            column_gap: Val::Px(2.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        children![audio_overlay::bar_title(), title, artist],
    );

    let play_btn = compact_play_button(icons.pause_filled(), icons.play_filled(), icons.playback_loading_ring());
    let zone_btn = (
        ds::icon_button_root(i18n.t("zone-title"), ButtonKind::Ghost),
        Name::new("ordinary-zone"),
        OrdinaryZoneAnchor::Desktop,
        Node::default(),
        observe(|event: On<TapActivate>, mut commands: Commands| {
            request_zone_panel(event.entity, &mut commands);
        }),
        children![ds::button_icon(icons.playback_zone())],
    );
    let (button, hovered, tab, _, accessibility) = ui_widget::design_system::icon_button_root(
        i18n.t("player-expand"),
        ui_widget::design_system::ButtonKind::Ghost,
    );

    let swipe_area = (
        SwipeArea,
        button,
        hovered,
        tab,
        accessibility,
        SwipeGestureState::default(),
        UiTransform::default(),
        Name::new("control_bar_track_info_area"),
        Node {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::Percent(0.0),
            align_items: AlignItems::Center,
            min_width: Val::Px(0.0),
            column_gap: Val::Px(10.0),
            overflow: Overflow::clip(),
            ..default()
        },
        observe(on_swipe_navigate),
        observe(on_swipe_drag_start),
        observe(on_swipe_drag),
        observe(on_swipe_drag_end),
        observe(on_swipe_cancel),
        children![cover, track_info],
    );

    // Stop belongs to the overlay, outside the link and its swipe gesture.
    let track = (
        ClassList::new("ordinary-track-group"),
        Node {
            flex_grow: 1.,
            flex_basis: Val::ZERO,
            min_width: Val::ZERO,
            align_items: AlignItems::Center,
            column_gap: px(8),
            ..default()
        },
        children![swipe_area, audio_overlay::Surface::Bar],
    );
    let timeline = (
        Name::new("control_bar_progress_row"),
        UiControlBarProgressRow,
        ClassList::new("ordinary-timeline"),
        Node {
            display: Display::None,
            height: px(44),
            min_width: px(44),
            flex_basis: Val::ZERO,
            align_items: AlignItems::Center,
            ..default()
        },
        {
            let slider_options = SliderOptions {
                label: i18n.t("player-progress"),
                step: 1.0,
                precision: 0,
            };
            Children::spawn(SpawnWith(move |children: &mut ChildSpawner| {
                let parent = children.target_entity();
                let scene = ds::slider_with_options(0.0, 0.0, 100.0, slider_options);
                match children.world_mut().spawn_scene(scene) {
                    Ok(mut slider) => {
                        slider.insert((
                            ChildOf(parent),
                            Name::new("ordinary_playback_progress"),
                            ClassList::new("ly-slider ly-slider-control ordinary-playback-progress"),
                            ds::SliderPixelSnap,
                            UiControlBarProgress,
                            UiControlBarProgressTotalMs { total_ms: 0 },
                            UiControlBarMarker,
                            UiZoneId(String::new()),
                        ));
                    }
                    Err(error) => error!(?error, "could not mount playback progress control"),
                }
            }))
        },
    );
    (
        UiControlBar,
        audio_overlay::OverlayHost,
        Name::new("control_bar"),
        Node {
            min_width: Val::ZERO,
            align_items: AlignItems::Center,
            ..default()
        },
        children![track, timeline, zone_btn, play_btn],
    )
}

fn compact_play_button(pause_icon: UiSvg, play_icon: UiSvg, loading_icon: UiSvg) -> impl Bundle {
    play_button(
        pause_icon,
        play_icon,
        loading_icon,
        Node {
            position_type: PositionType::Relative,
            width: Val::Px(44.0),
            height: Val::Px(44.0),
            border_radius: BorderRadius::all(Val::Px(9999.0)),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..default()
        },
        Node {
            position_type: PositionType::Absolute,
            width: Val::Px(20.0),
            height: Val::Px(20.0),
            ..default()
        },
        Val::Px(44.0),
    )
}

fn play_button(
    pause_icon: UiSvg,
    play_icon: UiSvg,
    loading_icon: UiSvg,
    root: Node,
    icon: Node,
    loading_size: Val,
) -> impl Bundle {
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Primary);
    classes.add("ordinary-playback-toggle");
    (
        classes,
        UiControlBarPlayBtn,
        UiControlBarMarker,
        UiZoneId(String::new()),
        button,
        hovered,
        tab,
        root,
        observe(|_: On<TapActivate>, mut commands: Commands| {
            commands.trigger(CtrlPlay);
        }),
        children![
            (
                UiControlBarPlayBtnPlaying,
                pause_icon,
                icon.clone(),
                TextColor::default(),
                Visibility::Hidden
            ),
            (
                UiControlBarPlayBtnPaused,
                play_icon,
                icon,
                TextColor::default(),
                Visibility::Visible
            ),
            (
                UiControlBarPlayBtnLoading,
                loading_icon,
                Node {
                    position_type: PositionType::Absolute,
                    width: loading_size,
                    height: loading_size,
                    ..default()
                },
                bevy_resvg::prelude::SvgSize::auto(),
                Pickable::IGNORE,
                TextColor::default(),
                ui_widget::SpinnerSpeed(std::f32::consts::TAU / 1.4),
                UiTransform::default(),
                Visibility::Hidden,
            ),
        ],
    )
}

// ─── Swipe Observers ────────────────────────────────────────────────────────

// Button/TapActivate owns taps (including small jitter). DragEnd only owns
// horizontal skips; otherwise a tiny drag would navigate once at Click and
// again at DragEnd.
fn on_swipe_navigate(_ev: On<TapActivate>, mut router: PageNavigator) {
    if let Err(err) = router.push(page_location(R_PLAYER, PageArgs::new())) {
        error!(?err, "push player route failed");
    }
}

fn on_swipe_drag_start(
    ev: On<PointerDragStart>,
    mut states: Query<&mut SwipeGestureState, With<SwipeArea>>,
    projection: Option<Res<crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection>>,
) {
    if projection
        .as_deref()
        .is_some_and(|p| p.presentation().idle || p.snapshot().is_some_and(|state| !state.can_navigate()))
    {
        return;
    }
    if let Ok(mut state) = states.get_mut(ev.entity)
        && state.input.is_none()
        && ev.button == bevy::picking::pointer::PointerButton::Primary
    {
        state.input = Some((ev.pointer.id, ev.button));
        state.horizontal = None;
    }
}

fn on_swipe_cancel(
    ev: On<PointerCancel>,
    mut areas: Query<(&mut SwipeGestureState, &mut UiTransform), With<SwipeArea>>,
) {
    if let Ok((mut state, mut transform)) = areas.get_mut(ev.entity)
        && state.input.is_some_and(|(pointer, _)| pointer == ev.pointer.id)
    {
        state.input = None;
        transform.translation = Val2::ZERO;
    }
}

fn on_swipe_drag(ev: On<PointerDrag>, mut areas: Query<(&mut SwipeGestureState, &mut UiTransform), With<SwipeArea>>) {
    if let Ok((mut state, mut transform)) = areas.get_mut(ev.entity)
        && state.input == Some((ev.pointer.id, ev.button))
    {
        if ev.distance.length_squared() < 8.0 * 8.0 && state.horizontal.is_none() {
            return;
        }
        if !*state
            .horizontal
            .get_or_insert_with(|| ev.distance.x.abs() > ev.distance.y.abs() * SWIPE_VERTICAL_LOCK_RATIO)
        {
            return;
        }
        let offset = Val::Px(ev.distance.x.clamp(-SWIPE_MAX_OFFSET_PX, SWIPE_MAX_OFFSET_PX));
        if transform.translation.x != offset {
            transform.translation.x = offset;
        }
    }
}

fn on_swipe_drag_end(
    ev: On<PointerDragEnd>,
    mut commands: Commands,
    mut areas: Query<(&mut SwipeGestureState, &mut UiTransform), With<SwipeArea>>,
) {
    let Ok((mut state, mut transform)) = areas.get_mut(ev.entity) else {
        return;
    };
    if state.input != Some((ev.pointer.id, ev.button)) {
        return;
    }
    state.input = None;
    transform.translation = Val2::ZERO;
    if state.horizontal == Some(false) {
        return;
    }
    match classify_track_gesture(ev.distance) {
        SwipeIntent::Prev => {
            commands.trigger(CtrlPrev);
            crate::plugin::haptic::trigger_haptic_click();
        }
        SwipeIntent::Next => {
            commands.trigger(CtrlNext);
            crate::plugin::haptic::trigger_haptic_click();
        }
        SwipeIntent::None => {}
    }
}

fn classify_track_gesture(distance: Vec2) -> SwipeIntent {
    let is_horizontal = distance.x.abs() > distance.y.abs() * SWIPE_VERTICAL_LOCK_RATIO;
    if is_horizontal && distance.x.abs() > SWIPE_THRESHOLD_PX {
        if distance.x > 0.0 {
            SwipeIntent::Prev
        } else {
            SwipeIntent::Next
        }
    } else {
        SwipeIntent::None
    }
}

#[cfg(test)]
mod tests {
    use bevy::{math::Vec2, prelude::*};
    use bevy_resvg::prelude::{SvgAsset, UiSvg};

    use crate::ui::widget::control_bar::UiControlBarPlayBtn;

    use super::{SwipeIntent, classify_track_gesture};

    #[test]
    fn mobile_player_bar_play_button_uses_shared_control_authority_marker() {
        let mut world = World::new();
        let icon = || UiSvg(Handle::<SvgAsset>::default());
        world.spawn(super::compact_play_button(icon(), icon(), icon()));
        world.flush();

        assert_eq!(
            world
                .query_filtered::<Entity, With<UiControlBarPlayBtn>>()
                .iter(&world)
                .count(),
            1
        );
    }

    #[test]
    fn tap_is_owned_by_button_activation() {
        assert_eq!(classify_track_gesture(Vec2::new(4.0, 3.0)), SwipeIntent::None);
    }

    #[test]
    fn drag_beyond_slop_cancels_navigation_candidate() {
        assert_eq!(classify_track_gesture(Vec2::new(20.0, 4.0)), SwipeIntent::None);
    }

    #[test]
    fn horizontal_swipe_triggers_prev_or_next() {
        assert_eq!(classify_track_gesture(Vec2::new(72.0, 10.0)), SwipeIntent::Prev);
        assert_eq!(classify_track_gesture(Vec2::new(-72.0, 10.0)), SwipeIntent::Next);
    }

    #[test]
    fn vertical_drag_does_not_navigate_or_skip() {
        assert_eq!(classify_track_gesture(Vec2::new(8.0, 24.0)), SwipeIntent::None);
        assert_eq!(classify_track_gesture(Vec2::new(20.0, 40.0)), SwipeIntent::None);
    }

    #[test]
    fn track_gesture_cancel_resets_offset_and_does_not_skip_on_late_end() {
        use super::*;
        use bevy::{
            camera::NormalizedRenderTarget,
            picking::{
                backend::HitData,
                events::{Pointer, PointerCancel},
                pointer::{Location, PointerButton, PointerId},
            },
        };
        #[derive(Resource, Default)]
        struct Skips(usize);
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, crate::router_setup::TestNavigationPlugin::default()));
        crate::router_setup::test_support::settle_navigation(&mut app);
        app.init_resource::<Skips>()
            .add_observer(on_swipe_drag_start)
            .add_observer(on_swipe_drag)
            .add_observer(on_swipe_drag_end)
            .add_observer(on_swipe_cancel)
            .add_observer(|_: On<CtrlPrev>, mut calls: ResMut<Skips>| calls.0 += 1)
            .add_observer(|_: On<CtrlNext>, mut calls: ResMut<Skips>| calls.0 += 1);
        let entity = app
            .world_mut()
            .spawn((SwipeArea, SwipeGestureState::default(), UiTransform::default()))
            .id();
        let pointer = || {
            Pointer::new(
                PointerId::Touch(1),
                Location {
                    target: NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            )
        };
        let hit = || HitData::new(entity, 0., None, None);
        let start = || PointerDragStart {
            entity,
            pointer: pointer(),
            hit: hit(),
            button: PointerButton::Primary,
        };
        let end = || PointerDragEnd {
            entity,
            pointer: pointer(),
            button: PointerButton::Primary,
            distance: Vec2::new(80., 0.),
        };
        app.world_mut().trigger(start());
        app.world_mut().trigger(PointerDrag {
            entity,
            pointer: pointer(),
            button: PointerButton::Primary,
            distance: Vec2::new(80., 0.),
            delta: Vec2::new(80., 0.),
        });
        app.world_mut().flush();
        assert_eq!(
            app.world().get::<UiTransform>(entity).unwrap().translation.x,
            Val::Px(60.)
        );
        let mut other_pointer = pointer();
        other_pointer.id = PointerId::Touch(9);
        app.world_mut().trigger(PointerCancel {
            entity,
            pointer: other_pointer,
            hit: hit(),
        });
        app.world_mut().flush();
        assert_eq!(
            app.world().get::<UiTransform>(entity).unwrap().translation.x,
            Val::Px(60.)
        );
        app.world_mut().trigger(PointerCancel {
            entity,
            pointer: pointer(),
            hit: hit(),
        });
        app.world_mut().flush();
        assert_eq!(app.world().get::<UiTransform>(entity).unwrap().translation, Val2::ZERO);
        app.world_mut().trigger(end());
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Skips>().0, 0);
        app.world_mut().trigger(start());
        app.world_mut().trigger(end());
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Skips>().0, 1, "a new gesture still skips once");
    }
}
