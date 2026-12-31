//! Page state and responsive ownership. Flair owns dimensions; these systems
//! retain the same controls and scene anchor when the presentation changes.
use super::*;
use bevy::{
    ecs::system::{SystemParam, SystemState},
    window::PrimaryWindow,
};
use lianyin_share::structs::settings::PlayerPreferences;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlayerLayout {
    Portrait,
    Landscape,
}
impl PlayerLayout {
    fn for_viewport(viewport: Vec2) -> Self {
        if viewport.x <= viewport.y {
            Self::Portrait
        } else {
            Self::Landscape
        }
    }

    pub(super) fn scale_percent(self, preferences: PlayerPreferences) -> u8 {
        match self {
            Self::Portrait => preferences.portrait_scale_percent,
            Self::Landscape => preferences.landscape_scale_percent,
        }
    }

    pub(super) fn set_scale_percent(self, preferences: &mut PlayerPreferences, percent: u8) {
        match self {
            Self::Portrait => preferences.portrait_scale_percent = percent,
            Self::Landscape => preferences.landscape_scale_percent = percent,
        }
    }
}

/// Geometry follows the composition unit. Short landscape windows retain a
/// minimum type scale while still respecting the player's zoom setting.
#[derive(Clone, Copy)]
pub(super) struct ViewportMetrics {
    pub unit: f32,
    pub type_unit: f32,
    pub narrow: bool,
}
impl ViewportMetrics {
    pub(super) fn scale_percent(viewport: Vec2, preferences: PlayerPreferences) -> u8 {
        PlayerLayout::for_viewport(viewport).scale_percent(preferences)
    }

    pub fn new(viewport: Vec2, scale_percent: u8) -> Self {
        let narrow = PlayerLayout::for_viewport(viewport) == PlayerLayout::Portrait;
        let reference = if narrow {
            Vec2::new(390.0, 844.0)
        } else {
            Vec2::new(1200.0, 800.0)
        };
        let scale = scale_percent as f32 / 100.0;
        let unit = (viewport / reference).min_element() * scale;
        Self {
            unit,
            type_unit: if narrow { unit } else { unit.max(0.8 * scale) },
            narrow,
        }
    }
}

#[derive(SystemParam)]
pub(super) struct PlayerLayoutQueries<'w, 's> {
    projection: Option<Res<'w, CurrentZonePlaybackProjection>>,
    viewport: PlayerViewport<'w, 's>,
    touch: Option<Res<'w, crate::ui::viewport::TouchControls>>,
    settings: Option<Res<'w, preferences::Preferences>>,
    cover: Option<Res<'w, scene::LiveCover>>,
    ordinary_theme: Option<Res<'w, ui_widget::UiTheme>>,
    insets: Option<Res<'w, SafeAreaInsets>>,
    body: Query<'w, 's, &'static ComputedNode, With<PlayerPageBody>>,
    layers: Query<'w, 's, &'static mut Visibility, With<sections::CoverLayer>>,
    center_content: Query<
        'w,
        's,
        (
            Entity,
            &'static Node,
            Option<&'static ChildOf>,
            Has<sections::EmptyState>,
            Has<chrome::LyricsView>,
        ),
        (
            Or<(
                With<sections::CoverLayer>,
                With<sections::EmptyState>,
                With<chrome::LyricsView>,
            )>,
            Without<chrome::AuxiliaryRow>,
            Without<panels::AppearanceAnchor>,
        ),
    >,
    actions: Query<
        'w,
        's,
        (
            Entity,
            &'static chrome::Action,
            &'static Node,
            &'static ChildOf,
            Has<bevy::ui::InteractionDisabled>,
        ),
        (Without<chrome::AuxiliaryRow>, Without<panels::AppearanceAnchor>),
    >,
    dock: DockLayout<'w, 's>,
    roots: Query<'w, 's, (Entity, Option<&'static PlayerAppearance>), With<PlayerPageRoot>>,
    appearance_anchors:
        Query<'w, 's, &'static mut Node, (With<panels::AppearanceAnchor>, Without<chrome::AuxiliaryRow>)>,
    progress: Query<'w, 's, &'static mut Visibility, (With<PlayerPageProgressSection>, Without<sections::CoverLayer>)>,
    live_status: Query<
        'w,
        's,
        &'static mut Visibility,
        (
            With<PlayerPageLiveStatus>,
            Without<PlayerPageProgressSection>,
            Without<sections::CoverLayer>,
        ),
    >,
}

#[derive(SystemParam)]
struct DockLayout<'w, 's> {
    auxiliary: Query<
        'w,
        's,
        (
            Entity,
            &'static mut chrome::AuxiliaryRow,
            &'static mut Node,
            Option<&'static Children>,
        ),
    >,
    track: Query<'w, 's, (Entity, Option<&'static Children>), With<chrome::AuxiliaryLeft>>,
    output: Query<'w, 's, (Entity, Option<&'static Children>), With<chrome::AuxiliaryRight>>,
}

impl DockLayout<'_, '_> {
    fn arrange(&mut self, portrait: bool, commands: &mut Commands) {
        let Ok((row, mut group, mut node, actions)) = self.auxiliary.single_mut() else {
            return;
        };
        if portrait == actions.is_some() {
            return;
        }
        let (Ok((left, track)), Ok((right, output))) = (self.track.single(), self.output.single()) else {
            return;
        };
        // Move the existing anchors and switch the row in the same update.
        // A frame under a hidden parent would close an open popover on rotation.
        if let Some(actions) = actions {
            let (track, output) = actions.split_at(group.track_count);
            commands.entity(left).add_children(track);
            commands.entity(right).add_children(output);
            node.display = Display::None;
        } else if let (Some(track), Some(output)) = (track, output) {
            group.track_count = track.len();
            commands.entity(row).add_children(track).add_children(output);
            node.display = Display::Flex;
        }
    }
}

pub(super) fn sync_player_page_pane_visibility(
    state: Res<PlayerPagePaneState>,
    mut queries: PlayerLayoutQueries,
    mut commands: Commands,
) {
    if queries.roots.is_empty() {
        return;
    }
    apply(state.active, &mut queries, &mut commands);
}

pub(super) fn apply_player_page_pane_visibility(world: &mut World, active: PlayerPagePane) {
    fn project(In(active): In<PlayerPagePane>, mut queries: PlayerLayoutQueries, mut commands: Commands) {
        apply(active, &mut queries, &mut commands);
    }
    world
        .run_system_cached_with(project, active)
        .expect("layout projection uses only optional resources and component queries");
}

fn apply(active: PlayerPagePane, queries: &mut PlayerLayoutQueries, commands: &mut Commands) {
    let projection = queries.projection.as_deref();
    let snapshot = projection.and_then(CurrentZonePlaybackProjection::snapshot);
    let presentation = projection
        .map(CurrentZonePlaybackProjection::presentation)
        .unwrap_or_default();
    let preparing = presentation.preparing_source;
    let song_source = preparing || snapshot.is_none_or(crate::playback_display::uses_song_metadata);
    let idle = presentation.idle;
    let lyrics = !idle && song_source && active == PlayerPagePane::Lyrics;
    // Keep the cover geometry for the scene while reading lyrics. Removed
    // panes must also leave Tab order, including all retained lyric rows.
    for (entity, node, parent, empty, lyric_pane) in &queries.center_content {
        let shown = if lyric_pane { lyrics } else { empty == idle };
        ui_widget::focus::sync_flex(commands, entity, node, shown, parent.map_or(entity, ChildOf::parent));
    }
    for mut visibility in &mut queries.progress {
        visibility.set_if_neq(if !presentation.live {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    for mut visibility in &mut queries.live_status {
        visibility.set_if_neq(if presentation.live {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    for mut visibility in &mut queries.layers {
        visibility.set_if_neq(if lyrics {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        });
    }
    // The cover layer retains layout, but its lyric shortcut must leave keyboard navigation.
    for (entity, action, node, parent, disabled) in &queries.actions {
        if !matches!(action, chrome::Action::Lyrics) {
            continue;
        }
        let next_disabled = idle || lyrics || !song_source;
        if disabled != next_disabled {
            if next_disabled {
                commands.entity(entity).insert(bevy::ui::InteractionDisabled);
            } else {
                commands.entity(entity).remove::<bevy::ui::InteractionDisabled>();
            }
        }
        ui_widget::focus::sync_flex(commands, entity, node, song_source && !idle, parent.parent());
    }
    let Some(viewport) = queries.viewport.size() else {
        return;
    };
    let settings = queries.settings.as_ref().map(|p| p.value).unwrap_or_default();
    let scale_percent = ViewportMetrics::scale_percent(viewport, settings);
    let metrics = ViewportMetrics::new(viewport, scale_percent);
    let narrow = metrics.narrow;
    queries.dock.arrange(narrow, commands);
    let palette = queries.cover.as_ref().map(|c| c.palette).unwrap_or_default();
    let theme = theme::Theme::for_player(palette, settings.light_mode, queries.ordinary_theme.as_deref());
    let insets = queries
        .insets
        .as_deref()
        .map(SafeAreaInsets::system_edges)
        .unwrap_or_default();
    // Measure the space left by the actual header, dock and safe area.
    let body_height = queries
        .body
        .single()
        .ok()
        .map(|node| node.size().y * node.inverse_scale_factor)
        .filter(|height| !narrow && *height > 0.0);
    let ui_scale = queries.viewport.scale.as_ref().map_or(1.0, |scale| scale.0);
    let key = PlayerAppearance {
        ui_scale,
        body_height,
        theme,
        viewport,
        insets,
        narrow,
        scale_percent,
        touch: queries.touch.is_some(),
    };
    for (root, previous) in &queries.roots {
        if previous == Some(&key) {
            continue;
        }
        if let Ok(mut anchor) = queries.appearance_anchors.single_mut() {
            anchor.set_if_neq(key.panel_anchor());
        }
        let (mut inline, colors) = theme.inline(viewport, scale_percent, body_height, ui_scale, key.touch);
        let (top, side) = key.margins(metrics.unit);
        for (name, value) in [
            ("--player-safe-area-top", insets.top),
            ("--player-safe-area-right", insets.right),
            ("--player-safe-area-bottom", insets.bottom),
            ("--player-safe-area-left", insets.left),
            ("--player-top-inset", insets.top.max(top)),
            ("--player-left-inset", insets.left.max(side)),
            ("--player-right-inset", insets.right.max(side)),
            (
                "--player-bottom-inset",
                insets.bottom.max(if narrow { 8.0 } else { 12.0 } * metrics.unit),
            ),
        ] {
            inline.set(name, format!("{value:.2}px"));
        }
        commands
            .entity(root)
            .insert((inline, colors, key, BackgroundColor(theme.paper())));
    }
}

#[derive(Component, Clone, Copy, PartialEq)]
pub(crate) struct PlayerAppearance {
    ui_scale: f32,
    body_height: Option<f32>,
    theme: theme::Theme,
    viewport: Vec2,
    insets: ui_widget::design_system::OverlayViewportInsets,
    narrow: bool,
    scale_percent: u8,
    touch: bool,
}

impl PlayerAppearance {
    fn margins(&self, unit: f32) -> (f32, f32) {
        if self.narrow {
            (12. * unit, 17. * unit)
        } else {
            (20. * unit, 40. * unit)
        }
    }

    // The panel stays under a stable pointer while previewing page zoom.
    fn panel_anchor(&self) -> Node {
        let unit = ViewportMetrics::new(self.viewport, 100).unit;
        let (top, side) = self.margins(unit);
        Node {
            position_type: PositionType::Absolute,
            top: px(self.insets.top.max(top)),
            right: px(self.insets.right.max(side)),
            width: px(44. * unit),
            height: px(44. * unit),
            ..default()
        }
    }

    pub(super) fn unit(&self) -> f32 {
        ViewportMetrics::new(self.viewport, self.scale_percent).unit
    }
    pub(super) fn surface(&self) -> Color {
        self.theme.surface()
    }
    pub(super) fn is_narrow(&self) -> bool {
        self.narrow
    }

    #[cfg(any(target_os = "android", target_os = "ios", test))]
    pub(crate) fn system_bar_theme(&self) -> ui_widget::ThemeId {
        if self.theme.dark {
            ui_widget::ThemeId::DarkFlat
        } else {
            ui_widget::ThemeId::LightFlat
        }
    }
}

/// The full-window route uses current UI logical units. Measured geometry is
/// the fallback for hosts without a primary window.
#[derive(SystemParam)]
struct PlayerViewport<'w, 's> {
    roots: Query<'w, 's, &'static ComputedNode, With<PlayerPageRoot>>,
    windows: Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    scale: Option<Res<'w, UiScale>>,
}
impl PlayerViewport<'_, '_> {
    fn size(&self) -> Option<Vec2> {
        let scale = self.scale.as_ref().map_or(1.0, |s| s.0);
        if let Ok(window) = self.windows.single() {
            return Some(Vec2::new(window.width(), window.height()) / scale);
        }
        self.roots
            .iter()
            .map(|node| node.content_box().size() * node.inverse_scale_factor)
            .find(|size| size.min_element() > 0.0)
    }
}

/// World-only consumers share the same viewport projection and cached queries.
pub(super) struct PlayerViewportQueries {
    state: SystemState<PlayerViewport<'static, 'static>>,
}
impl FromWorld for PlayerViewportQueries {
    fn from_world(world: &mut World) -> Self {
        Self {
            state: SystemState::new(world),
        }
    }
}
impl PlayerViewportQueries {
    pub(super) fn size(&mut self, world: &World) -> Option<Vec2> {
        self.state.get(world).ok()?.size()
    }
}
