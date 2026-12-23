//! Production adapter: real content and measured UI geometry feed the shared
//! renderer. Playback, image requests and window scheduling keep their owners.
use super::*;
use bevy::ecs::system::SystemParam;
use bevy::{
    image::{ImageAddressMode, ImageLoaderSettings, ImageSampler, ImageSamplerDescriptor},
    text::{FontSize, LetterSpacing, LineHeight, RemSize},
    window::RequestRedraw,
};
use lianyin_player_scene::{self as render, Geometry, SceneActivity, SceneAssets, SceneInput, SceneSystems, TextRun};

#[derive(Component)]
pub(crate) struct PlayerUiCamera;

#[derive(Resource, Default)]
pub(super) struct LiveCover {
    pub image: Option<Handle<Image>>,
    pub palette: super::palette::CoverPalette,
}
#[derive(Resource, Default)]
struct Mounted {
    owner: Option<Entity>,
}
#[derive(Component, Default, Clone)]
pub(super) struct Background;

#[derive(Resource, Default)]
struct Occluded(bool);

pub(crate) fn install(app: &mut App) {
    app.add_plugins(render::PlayerScenePlugin)
        .init_resource::<LiveCover>()
        .init_resource::<Mounted>()
        .init_resource::<Occluded>()
        .add_systems(
            Update,
            (visibility, effect_preferences)
                .after(PageNavigationSet::Published)
                .before(SceneSystems::Animate),
        )
        .add_systems(
            PostUpdate,
            project
                .after(bevy::ui::UiSystems::Layout)
                .before(SceneSystems::Geometry),
        )
        .add_systems(PostUpdate, redraw.after(SceneSystems::Geometry))
        .add_systems(
            PostUpdate,
            sync_glass
                .after(SceneSystems::Geometry)
                .before(bevy::ui::UiSystems::PostLayout),
        );
    if completion_wake_enabled() {
        app.init_resource::<ui_widget::UiWake>();
        let wake = app.world().resource::<ui_widget::UiWake>().clone();
        render::set_update_waker(app, std::task::Waker::from(std::sync::Arc::new(wake)));
    }
}

fn completion_wake_enabled() -> bool {
    #[cfg(feature = "perf-probe")]
    match std::env::var("LIANYIN_PERF_SCENE_WAKE").as_deref() {
        Ok("1") => return true,
        Ok("0") => return false,
        Ok(_) => warn!("Ignoring invalid LIANYIN_PERF_SCENE_WAKE; expected 0 or 1"),
        Err(_) => {}
    }
    true
}

fn visibility(
    mut events: MessageReader<bevy::window::WindowOccluded>,
    mut hidden: ResMut<Occluded>,
    mut input: Option<ResMut<SceneInput>>,
    windows: Query<&Window>,
    pages: Query<&InheritedVisibility, With<PlayerPageRoot>>,
    panels: Query<(&super::panel_host::PanelHost, &Visibility)>,
    navigation: Res<PageNavigationState>,
) {
    for event in events.read() {
        hidden.0 = event.occluded;
    }
    if let Some(input) = input.as_mut() {
        let visible = navigation.current().is_some_and(|page| page.route_id == R_PLAYER)
            && !hidden.0
            && pages.iter().all(|visible| visible.get())
            && windows.iter().any(|window| window.visible)
            && !panels
                .iter()
                .any(|(panel, visible)| panel.fullscreen && *visible != Visibility::Hidden);
        if input.visible != visible {
            input.visible = visible;
        }
    }
}

#[derive(SystemParam)]
struct Queries<'w, 's> {
    pages: Query<
        'w,
        's,
        (
            Entity,
            Option<&'static ComputedNode>,
            Option<&'static UiGlobalTransform>,
            Option<&'static InheritedVisibility>,
        ),
        With<PlayerPageRoot>,
    >,
    covers: Query<'w, 's, (&'static ComputedNode, &'static UiGlobalTransform), With<PlayerPageCoverFrame>>,
    texts: Query<
        'w,
        's,
        (
            &'static ComputedNode,
            &'static UiGlobalTransform,
            &'static Text,
            &'static TextFont,
            &'static TextColor,
            Option<&'static LineHeight>,
            Option<&'static LetterSpacing>,
            Has<PlayerPageTitle>,
        ),
        Or<(
            With<PlayerPageTitle>,
            With<chrome::CurrentLyric>,
            With<chrome::NextLyric>,
        )>,
    >,
    windows: Query<'w, 's, &'static Window>,
    panels: Query<'w, 's, (&'static super::panel_host::PanelHost, &'static Visibility)>,
    backgrounds: Query<'w, 's, Entity, With<Background>>,
    images: Query<'w, 's, &'static mut ImageNode, With<PlayerPageCover>>,
    preferences: Res<'w, preferences::Preferences>,
    live: Res<'w, LiveCover>,
    ordinary_theme: Option<Res<'w, ui_widget::UiTheme>>,
    pane: Res<'w, PlayerPagePaneState>,
    projection: Option<Res<'w, CurrentZonePlaybackProjection>>,
    navigation: Res<'w, PageNavigationState>,
    occluded: Res<'w, Occluded>,
    rem: Option<Res<'w, RemSize>>,
    breakpoint: Option<Res<'w, crate::ui::viewport::ViewportSize>>,
}

fn project(
    mut queries: Queries,
    mounted: Res<Mounted>,
    mut input: Option<ResMut<SceneInput>>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut commands: Commands,
) {
    let Some((page, node, transform, inherited)) = queries.pages.iter().next() else {
        if mounted.owner.is_some() {
            commands.queue(|world: &mut World| {
                render::unmount(world);
                world.resource_mut::<Mounted>().owner = None;
                *world.resource_mut::<LiveCover>() = LiveCover::default();
            });
        }
        return;
    };
    // Keep the last rendered image and geometry while retained. Visibility is
    // updated before animation; return to the route reprojects current content.
    let same_owner = mounted.owner == Some(page);
    if same_owner && input.as_ref().is_some_and(|input| !input.visible) {
        return;
    }
    let Some((node, transform)) = node.zip(transform).filter(|(node, _)| node.size().min_element() > 0.0) else {
        return;
    };
    let extent = node.size().as_uvec2().max(UVec2::ONE);
    let origin = transform.translation - node.size() * 0.5;
    let scale = 1.0 / node.inverse_scale_factor;
    let visible = inherited.is_none_or(|visible| visible.get());
    if same_owner && let Some(input) = input.as_mut() {
        // The projection reports actual field changes, including text removals.
        // Do not dirty the resource merely by borrowing it for comparison.
        if project_input(
            input.bypass_change_detection(),
            &queries,
            extent,
            origin,
            scale,
            visible,
        ) {
            input.set_changed();
            redraw.write(RequestRedraw);
        }
    } else {
        let mut input = SceneInput::default();
        project_input(&mut input, &queries, extent, origin, scale, visible);
        let background = queries.backgrounds.iter().next();
        commands.queue(move |world: &mut World| {
            if same_owner {
                world.insert_resource(input);
                world.resource_mut::<Messages<RequestRedraw>>().write(RequestRedraw);
                return;
            }
            let normal = world
                .resource::<AssetServer>()
                .load_builder()
                .with_settings::<ImageLoaderSettings>(|s| {
                    s.is_srgb = false;
                    s.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
                        address_mode_u: ImageAddressMode::Repeat,
                        address_mode_v: ImageAddressMode::Repeat,
                        ..ImageSamplerDescriptor::linear()
                    });
                })
                .load("player/water-normal.jpg");
            let image = render::mount(world, page, input, SceneAssets { normal });
            // Reuse the node that already participated in this frame's layout.
            if let Some(background) = background {
                world
                    .entity_mut(background)
                    .insert(ImageNode::new(image).with_mode(NodeImageMode::Stretch));
            }
            world.resource_mut::<Mounted>().owner = Some(page);
        });
    }
    // Keep ImageNode identity for existing cover guards; the sleeve is the clear image.
    for mut image in &mut queries.images {
        if image.color.alpha() != 0.0 {
            image.color.set_alpha(0.0);
        }
    }
}

fn replace_if_changed<T: PartialEq>(current: &mut T, next: T) -> bool {
    if *current == next {
        return false;
    }
    *current = next;
    true
}

fn project_input(
    input: &mut SceneInput,
    queries: &Queries,
    extent: UVec2,
    origin: Vec2,
    scale: f32,
    inherited: bool,
) -> bool {
    let cover = queries
        .covers
        .iter()
        .find(|(n, _)| n.size().min_element() > 0.0)
        .map(|(n, t)| Rect::from_center_size(t.translation - origin, n.size()))
        .unwrap_or(input.geometry.cover);
    let preferences = queries.preferences.value;
    let viewport = extent.as_vec2() / scale;
    let scale_percent = layout::ViewportMetrics::scale_percent(viewport, preferences);
    let mut changed = replace_if_changed(
        &mut input.geometry,
        Geometry {
            target_size: extent,
            viewport: URect::from_corners(UVec2::ZERO, extent),
            cover,
            detail_scale: scale * layout::ViewportMetrics::new(viewport, scale_percent).unit,
        },
    );
    if input.cover != queries.live.image {
        input.cover.clone_from(&queries.live.image);
        changed = true;
    }
    let palette = queries.live.palette;
    changed |= replace_if_changed(
        &mut input.palette,
        palette
            .scene(theme::Theme::for_player(palette, preferences.light_mode, queries.ordinary_theme.as_deref()).dark),
    );
    changed |= replace_if_changed(&mut input.cover_visible, queries.pane.active == PlayerPagePane::Cover);
    changed |= replace_if_changed(
        &mut input.playing,
        queries
            .projection
            .as_ref()
            .and_then(|p| p.snapshot())
            .and_then(|s| s.playback_state)
            == Some(PlaybackState::Playing),
    );
    changed |= replace_if_changed(
        &mut input.visible,
        queries
            .navigation
            .current()
            .is_some_and(|page| page.route_id == R_PLAYER)
            && !queries
                .panels
                .iter()
                .any(|(panel, visible)| panel.fullscreen && *visible != Visibility::Hidden)
            && !queries.occluded.0
            && inherited
            && queries.windows.iter().any(|w| w.visible),
    );
    if !input.foreground_text.is_empty() {
        input.foreground_text.clear();
        changed = true;
    }
    let reflection_width = render::reflection_width(extent.as_vec2());
    changed |= replace_if_changed(
        &mut input.reflection_size,
        UVec2::new(reflection_width.round() as u32, extent.y),
    );
    let rem = queries.rem.as_deref().copied().unwrap_or_default();
    let compact = queries
        .breakpoint
        .as_ref()
        .is_some_and(|breakpoint| **breakpoint < crate::ui::viewport::ViewportSize::Medium);
    let alpha = if input.cover_visible && !compact { 1.0 } else { 0.2 };
    // Scene coordinates are physical pixels; keep this anchor independent of
    // foreground/control-bar layout and do not multiply DPI/page scale twice.
    let reflection_right = reflection_width * 0.78;
    let offset_y = if extent.x <= extent.y {
        queries
            .texts
            .iter()
            .find_map(|(node, transform, _, _, _, _, _, title)| {
                title.then_some(extent.y as f32 * 0.18 - (transform.translation.y - node.size().y * 0.5 - origin.y))
            })
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let mut count = 0;
    for (node, transform, text, font, color, line_height, spacing, title) in queries
        .texts
        .iter()
        .filter(|(node, _, _, _, _, _, _, _)| node.size().min_element() > 0.0)
    {
        let mut font = font.clone();
        let font_size = font.font_size.eval(extent.as_vec2() / scale, rem);
        font.font_size = FontSize::Px(font_size * scale);
        let height = match line_height.copied().unwrap_or_default() {
            LineHeight::Px(value) => value,
            LineHeight::RelativeToFont(value) => value * font_size,
        } * scale;
        let spacing = match spacing.copied().unwrap_or_default() {
            LetterSpacing::Px(value) => value,
            LetterSpacing::Rem(value) => value * rem.0,
        } * scale;
        let position = Vec2::new(
            reflection_right - node.size().x,
            transform.translation.y - node.size().y * 0.5 - origin.y + offset_y,
        );
        let color = color.0.with_alpha(color.0.alpha() * alpha);
        let max_width = node.size().x.max(1.0);
        let max_lines = Some(if title { 2 } else { 1 });
        if let Some(run) = input.reflected_text.get_mut(count) {
            if run.text != text.0 {
                run.text.clone_from(&text.0);
                changed = true;
            }
            changed |= replace_if_changed(&mut run.position, position);
            changed |= replace_if_changed(&mut run.font, font);
            changed |= replace_if_changed(&mut run.color, color);
            changed |= replace_if_changed(&mut run.line_height, height);
            changed |= replace_if_changed(&mut run.letter_spacing, spacing);
            changed |= replace_if_changed(&mut run.max_width, max_width);
            changed |= replace_if_changed(&mut run.max_lines, max_lines);
        } else {
            input.reflected_text.push(TextRun {
                text: text.0.clone(),
                position,
                font,
                color,
                line_height: height,
                letter_spacing: spacing,
                max_width,
                max_lines,
            });
            changed = true;
        }
        count += 1;
    }
    if input.reflected_text.len() != count {
        input.reflected_text.truncate(count);
        changed = true;
    }
    changed
}
fn redraw(
    activity: Res<SceneActivity>,
    mut demand: Option<ResMut<ui_widget::UiUpdateDemand>>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    if let Some(at) = activity.next_sample_at
        && let Some(demand) = demand.as_mut()
    {
        demand.wake_at(at);
    }
    if activity.needs_redraw {
        redraw.write(RequestRedraw);
    }
}

fn effect_preferences(preferences: Res<preferences::Preferences>, mut effects: ResMut<render::Effects>) {
    let p = preferences.value.effects;
    effects.set_if_neq(render::Effects {
        dynamic: p.dynamic,
        adaptive: p.adaptive,
        manual_fps: p.manual_fps as f32,
        render_scale: p.resolution_percent as f32 / 100.0,
    });
}

/// One backdrop belongs to the main UI camera. The active route selects either
/// the live UI prefix or the full-window player's external scene image.
fn sync_glass(
    mut commands: Commands,
    navigation: Res<PageNavigationState>,
    ordinary_theme: Option<Res<ui_widget::UiTheme>>,
    preferences: Res<preferences::Preferences>,
    cover: Res<LiveCover>,
    appearances: Query<&PlayerAppearance>,
    ui_scale: Res<UiScale>,
    output: Option<Res<render::SceneOutput>>,
    activity: Res<SceneActivity>,
    input: Option<Res<SceneInput>>,
    mut docks: Query<
        (
            Entity,
            &mut bevy_flair::prelude::ClassList,
            Option<&bevy_liquid_glass::GlassNode>,
        ),
        With<chrome::Dock>,
    >,
    mut cameras: Query<(Entity, Option<&mut bevy_liquid_glass::GlassBackdrop>), With<PlayerUiCamera>>,
    shell_panes: Query<(
        Entity,
        Ref<crate::ui::layout::ShellGlassPane>,
        Has<crate::ui::layout::ShellNavigationBar>,
        Ref<ComputedNode>,
        Option<&bevy_liquid_glass::GlassNode>,
    )>,
    breakpoint: Option<Res<crate::ui::viewport::ViewportSize>>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    use bevy_liquid_glass::{
        GlassBackdrop, GlassBackdropRefresh, GlassBlurQuality, GlassLighting, GlassNode, GlassShadow, GlassShape,
        GlassStyle,
    };
    use lianyin_share::structs::settings::PlayerToolbarStyle;
    if !navigation.current().is_some_and(|page| page.route_id == R_PLAYER) {
        use crate::ui::layout::{NAVIGATION_HEIGHT, ShellGlassPane};
        let Some(theme) = ordinary_theme else { return };
        if shell_panes.is_empty() {
            for (entity, old) in &mut cameras {
                apply_glass_backdrop(&mut commands, &mut redraw, entity, old, None, false);
            }
            return;
        }
        let surface = theme.color(&ui_widget::tokens::BG_CARD);
        let refresh = preferences.is_changed()
            || theme.is_changed()
            || navigation.is_changed()
            || breakpoint.as_ref().is_some_and(|value| value.is_changed());
        for (entity, pane, bottom_navigation, size, old) in &shell_panes {
            if old.is_some() && !refresh && !pane.is_changed() && !size.is_changed() {
                continue;
            }
            let pane = *pane;
            let shape = GlassShape {
                corner_radius: match pane {
                    ShellGlassPane::Navigation => NAVIGATION_HEIGHT / 2.0,
                    ShellGlassPane::Playback => {
                        if breakpoint.as_deref().copied().unwrap_or_default()
                            >= crate::ui::viewport::ViewportSize::Large
                        {
                            24.0
                        } else {
                            22.0
                        }
                    }
                },
                roundness: 2.0,
            };
            let (optics, mut style) = match pane {
                ShellGlassPane::Navigation => (
                    preferences.shell_glass.navigation,
                    GlassStyle {
                        fresnel_range: 18.0,
                        glare_range: 14.0,
                        shadow: GlassShadow {
                            color: Color::srgba(0.0, 0.0, 0.0, 0.16),
                            offset: Vec2::new(0.0, 5.0),
                            blur: 18.0,
                            spread: -8.0,
                        },
                        ..default()
                    },
                ),
                ShellGlassPane::Playback => (
                    preferences.shell_glass.playback,
                    GlassStyle {
                        shadow: GlassShadow {
                            color: Color::srgba(0.0, 0.0, 0.0, 0.24),
                            offset: Vec2::new(0.0, 8.0),
                            blur: 28.0,
                            spread: -14.0,
                        },
                        ..default()
                    },
                ),
            };
            apply_glass_optics(&mut style, optics, surface, 1.0);
            if matches!(pane, ShellGlassPane::Navigation) && !bottom_navigation {
                let short_side = size.size().min_element() * size.inverse_scale_factor();
                fit_toolbar_refraction(&mut style, short_side);
            }
            if old.is_none_or(|old| old.shape != shape || old.style != style) {
                commands.entity(entity).insert(GlassNode { shape, style });
                redraw.write(RequestRedraw);
            }
        }
        let backdrop = GlassBackdrop {
            source: None,
            blur_radius: preferences.shell_glass.blur * ui_scale.0,
            blur_quality: GlassBlurQuality::HalfResolution,
            refresh: GlassBackdropRefresh::EveryFrame,
        };
        for (entity, old) in &mut cameras {
            apply_glass_backdrop(&mut commands, &mut redraw, entity, old, Some(&backdrop), false);
        }
        return;
    }
    if input.as_ref().is_some_and(|input| !input.visible) {
        return;
    }
    let glass = preferences.value.toolbar == PlayerToolbarStyle::Glass;
    // Keep the on-demand backdrop and materials resident while the route is
    // cached. Removing them on departure would recreate a black first capture.
    // Hidden scene cameras stop and publish no changes, so no blur is requested.
    let active = glass && !docks.is_empty() && output.is_some();
    let p = preferences.value.glass;
    let unit = appearances.iter().next().map_or(1.0, PlayerAppearance::unit);
    // Backdrop blur uses window logical pixels (DPI only), while GlassNode
    // lengths use UI logical pixels. Edge falloff is quadratic in its range.
    let blur = p.blur * unit * ui_scale.0;
    let rim_scale = unit.sqrt();
    let theme = theme::Theme::for_player(cover.palette, preferences.value.light_mode, ordinary_theme.as_deref());
    for (entity, mut classes, old) in &mut docks {
        if classes.contains("is-simple") == glass {
            if glass {
                classes.remove("is-simple");
            } else {
                classes.add("is-simple");
            }
        }
        if active {
            // These persisted values are Native controls, not Web uniforms.
            // Optical distances share the port's original model. Stable lighting
            // has a separate calibrated glare default; see the migration record.
            let mut style = GlassStyle {
                lighting: GlassLighting::Stable,
                fresnel_range: 36.0 * rim_scale,
                glare_range: 30.0 * rim_scale,
                fresnel_hardness: 0.5,
                ..default()
            };
            apply_glass_optics(&mut style, p.optics, theme.surface(), unit);
            let next = GlassNode {
                shape: GlassShape {
                    corner_radius: 24.0 * unit,
                    roundness: 4.0,
                },
                style,
            };
            if old.is_none_or(|old| old.shape != next.shape || old.style != next.style) {
                commands.entity(entity).insert(next);
                redraw.write(RequestRedraw);
            }
        } else if old.is_some() {
            commands.entity(entity).remove::<GlassNode>();
        }
    }
    let backdrop = active.then(|| GlassBackdrop {
        source: output.as_ref().map(|output| output.image.clone()),
        blur_radius: blur,
        blur_quality: GlassBlurQuality::HalfResolution,
        refresh: GlassBackdropRefresh::OnDemand,
    });
    for (entity, old) in &mut cameras {
        apply_glass_backdrop(
            &mut commands,
            &mut redraw,
            entity,
            old,
            backdrop.as_ref(),
            activity.changed,
        );
    }
}

/// In glass.wesl the largest displacement is at grazing incidence:
/// tan(π/2 − asin(1/n)) = sqrt(n² − 1). Include the outer dispersion channel.
/// Keep weak refraction unchanged and smoothly limit stronger shifts to half
/// the lens radius, so pixels at the rim cannot pull in a distant cover.
fn fit_toolbar_refraction(style: &mut bevy_liquid_glass::GlassStyle, short_side: f32) {
    let radius = short_side * 0.5;
    let peak = style.refraction_distance
        * std::f32::consts::SQRT_2
        * 1000.
        * (style.refractive_index.powi(2) - 1.).sqrt()
        * (1. + style.dispersion * 0.02);
    let knee = radius * 0.25;
    if peak > knee {
        let ratio = knee / peak;
        style.refraction_distance *= ratio * (2. - ratio);
    }
}

fn apply_glass_optics(
    style: &mut bevy_liquid_glass::GlassStyle,
    optics: lianyin_share::structs::settings::GlassOptics,
    surface: Color,
    unit: f32,
) {
    style.refraction_thickness = optics.thickness * unit;
    style.refraction_distance = optics.distance * unit;
    style.dispersion = optics.dispersion;
    style.refractive_index = optics.ior;
    style.fresnel_strength = optics.fresnel;
    style.glare_strength = optics.glare;
    style.tint = surface.with_alpha(optics.opacity);
}

fn apply_glass_backdrop(
    commands: &mut Commands,
    redraw: &mut MessageWriter<RequestRedraw>,
    entity: Entity,
    old: Option<Mut<bevy_liquid_glass::GlassBackdrop>>,
    next: Option<&bevy_liquid_glass::GlassBackdrop>,
    refresh: bool,
) {
    match (old, next) {
        (Some(mut old), Some(next)) => {
            if old.source != next.source
                || old.blur_radius != next.blur_radius
                || old.blur_quality != next.blur_quality
                || old.refresh != next.refresh
            {
                *old = next.clone();
                redraw.write(RequestRedraw);
            } else if refresh {
                old.set_changed();
            }
        }
        (None, Some(next)) => {
            commands.entity(entity).insert(next.clone());
            redraw.write(RequestRedraw);
        }
        (Some(_), None) => {
            commands.entity(entity).remove::<bevy_liquid_glass::GlassBackdrop>();
        }
        (None, None) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_projection_declares_nonexclusive_access() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        let mut system = IntoSystem::into_system(project);
        assert!(!system.initialize(&mut world).is_exclusive());
    }

    #[test]
    fn retained_scene_projection_reuses_text_and_tracks_real_changes() {
        use crate::router_setup::test_support::{
            TestNavigationPlugin, push_page_fixture, register_page_fixture, settle_navigation,
        };
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TestNavigationPlugin))
            .init_resource::<preferences::Preferences>()
            .init_resource::<LiveCover>()
            .init_resource::<PlayerPagePaneState>()
            .init_resource::<Mounted>()
            .init_resource::<Occluded>()
            .add_message::<RequestRedraw>();
        register_page_fixture(&mut app, R_PLAYER, |world, _, _| {
            world
                .spawn((
                    PlayerPageRoot,
                    ComputedNode {
                        size: Vec2::new(800.0, 600.0),
                        inverse_scale_factor: 1.0,
                        ..default()
                    },
                    UiGlobalTransform::default(),
                ))
                .id()
        });
        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle_navigation(&mut app);
        let page = app
            .world_mut()
            .query_filtered::<Entity, With<PlayerPageRoot>>()
            .single(app.world())
            .unwrap();
        app.insert_resource(Mounted { owner: Some(page) })
            .insert_resource(SceneInput::default());
        app.world_mut().spawn(Window::default());
        let title = app
            .world_mut()
            .spawn((
                PlayerPageTitle,
                Text::new("Reflected title"),
                ComputedNode {
                    size: Vec2::new(300.0, 60.0),
                    inverse_scale_factor: 1.0,
                    ..default()
                },
                UiGlobalTransform::default(),
            ))
            .id();
        app.add_systems(PostUpdate, project);
        app.update();
        let original = app.world().resource::<SceneInput>();
        assert_eq!(original.reflected_text.len(), 1);
        assert_eq!(original.reflected_text[0].text, "Reflected title");
        let pointer = original.reflected_text[0].text.as_ptr();
        let tick = app.world().get_resource_ref::<SceneInput>().unwrap().last_changed();
        app.update();
        assert_eq!(
            app.world().get_resource_ref::<SceneInput>().unwrap().last_changed(),
            tick
        );
        assert_eq!(
            app.world().resource::<SceneInput>().reflected_text[0].text.as_ptr(),
            pointer
        );

        app.world_mut().resource_mut::<PlayerPagePaneState>().active = PlayerPagePane::Lyrics;
        app.update();
        let faded = app.world().resource::<SceneInput>().reflected_text[0].color.alpha();
        app.world_mut().resource_mut::<PlayerPagePaneState>().active = PlayerPagePane::Cover;
        app.world_mut().get_mut::<Text>(title).unwrap().0 = "Next title".into();
        app.update();
        assert_eq!(
            app.world().resource::<SceneInput>().reflected_text[0].text,
            "Next title"
        );
        assert!(app.world().resource::<SceneInput>().reflected_text[0].color.alpha() > faded);
        app.world_mut().despawn(title);
        app.update();
        assert!(app.world().resource::<SceneInput>().reflected_text.is_empty());
    }
}
