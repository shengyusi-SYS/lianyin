//! Workbench-only sample projection and host redraw/glass integration.
use super::*;
use bevy::{
    image::{ImageAddressMode, ImageLoaderSettings, ImageSampler, ImageSamplerDescriptor},
    render::renderer::RenderDevice,
    text::{FontSize, FontSource, FontWeight},
    window::RequestRedraw,
};
use lianyin_player_scene::{
    self as scene, Geometry, Palette, SceneActivity, SceneAssets, SceneInput, SceneSystems, TextRun,
};
#[path = "appearance.rs"]
mod appearance;
pub(super) use appearance::load as load_appearance;
pub(super) use scene::SceneOutput as StageTarget;
#[cfg(feature = "profile")]
pub(super) use scene::invalidate_environment;

#[derive(Component)]
pub(super) struct Anchor;
#[derive(Component)]
pub(super) struct StageImage;
#[derive(Resource)]
struct PreviewAssets {
    covers: [Handle<Image>; 2],
}

pub(super) struct StagePlugin;
impl Plugin for StagePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(scene::PlayerScenePlugin).init_resource::<Occluded>();
        app.add_systems(Update, visibility.before(animate));
        app.add_systems(Update, animate.before(SceneSystems::Animate));
        app.add_systems(
            PostUpdate,
            fit_target
                .after(bevy::ui::UiSystems::Layout)
                .before(SceneSystems::Geometry),
        );
        app.add_systems(
            PostUpdate,
            (refresh_host, sync_reactive_wait).after(SceneSystems::Geometry),
        );
    }
}
fn sync_reactive_wait(
    activity: Res<SceneActivity>,
    mut settings: ResMut<bevy_winit::WinitSettings>,
    mut baseline: Local<Option<std::time::Duration>>,
) {
    let bevy_winit::UpdateMode::Reactive { wait, .. } = settings.focused_mode else {
        return;
    };
    let baseline = *baseline.get_or_insert(wait);
    let next = activity
        .frame_interval
        .map_or(baseline, |interval| baseline.min(interval));
    if wait != next
        && let bevy_winit::UpdateMode::Reactive { wait, .. } = &mut settings.focused_mode
    {
        *wait = next;
    }
}
fn palette(sample: &ScenePreset) -> Palette {
    let rgb = |c: [f32; 3]| Color::srgb(c[0], c[1], c[2]).to_linear();
    let base = rgb(sample.palette.base);
    let dark = sample.theme == "dark";
    Palette {
        base,
        accent: rgb(sample.palette.accent),
        second: rgb(sample.palette.second),
        shadow: if dark {
            LinearRgba::new(base.red * 0.42, base.green * 0.42, base.blue * 0.42, 1.0)
        } else {
            rgb(sample.palette.ink)
        },
        dark: if dark { 1.0 } else { 0.0 },
    }
}
pub(super) fn setup(world: &mut World) -> Result<Handle<Image>> {
    let d = world.resource::<Design>();
    let covers = [d.fixture.cover.clone(), d.fixture.alternate.cover.clone()].map(|p| {
        world
            .resource::<AssetServer>()
            .load(format!("preview://workbench-assets/design-system/{p}"))
    });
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
    world.insert_resource(PreviewAssets { covers });
    // The tool has application lifetime; the production host supplies its route root.
    let owner = world.spawn(Name::new("scene-workbench-owner")).id();
    let size =
        anyhow::Context::context(world.query::<&Window>().iter(world).next(), "scene needs a window")?.physical_size();
    let mut input = SceneInput::default();
    input.geometry.target_size = size;
    input.geometry.viewport = URect::from_corners(UVec2::ZERO, size);
    project(world, &mut input);
    Ok(scene::mount(world, owner, input, SceneAssets { normal }))
}
fn project(world: &World, input: &mut SceneInput) {
    let d = world.resource::<Design>();
    let state = world.resource::<WorkbenchState>();
    let assets = world.resource::<PreviewAssets>();
    let spec = &d.reference.presets[state.preview * 2 + usize::from(!state.light)];
    let extent = input.geometry.viewport.size().as_vec2();
    let (width, height) = (extent.x.max(1.0), extent.y.max(1.0));
    let scale = (width / d.reference.width).min(height / d.reference.height);
    let r = &spec.cover;
    input.geometry.cover = Rect::from_corners(
        Vec2::new((r.x + 32.0) * scale, r.y * height / d.reference.height),
        Vec2::new(
            (r.x + 32.0) * scale + r.width * scale * 0.92,
            r.y * height / d.reference.height + r.height * scale * 0.92,
        ),
    );
    input.geometry.detail_scale = scale;
    input.cover = Some(assets.covers[state.preview].clone());
    input.palette = palette(spec);
    input.playing = state.playing;
    let font = |serif: bool, size: f32, bold: bool| TextFont {
        font: if serif {
            FontSource::Family("Noto Serif CJK SC".into())
        } else {
            FontSource::Handle(Handle::default())
        },
        font_size: FontSize::Px(size),
        weight: if bold { FontWeight::SEMIBOLD } else { FontWeight::NORMAL },
        ..default()
    };
    input.foreground_text = spec
        .texts
        .iter()
        .enumerate()
        .map(|(i, t)| TextRun {
            text: if state.hide_text { String::new() } else { t.text.clone() },
            position: Vec2::new(t.rect.x * scale, t.rect.y * height / 800.0),
            font: font(t.serif, t.size * scale * if i == 3 { 1.05 } else { 1.0 }, false),
            color: Color::srgb(t.color[0], t.color[1], t.color[2]).with_alpha(if i == 4 { 0.45 } else { 1.0 }),
            line_height: t.rect.height * scale,
            letter_spacing: t.letter_spacing * scale,
            max_width: 1200.0,
            max_lines: None,
        })
        .collect();
    input.reflected_text = [&spec.title, &spec.lyric, &spec.next_lyric]
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            let rgb = if i == 0 {
                if input.palette.dark > 0.5 {
                    [0.941, 0.847, 0.784]
                } else {
                    [0.357, 0.263, 0.216]
                }
            } else if input.palette.dark > 0.5 {
                [0.847, 0.769, 0.722]
            } else {
                [0.424, 0.333, 0.275]
            };
            TextRun {
                text: if state.hide_text { String::new() } else { value.clone() },
                position: Vec2::new([1180.0, 1184.0, 1186.0][i], [240.0, 376.0, 418.0][i]),
                font: font(true, [100.0, 30.0, 24.0][i], i == 0),
                color: Color::srgb(rgb[0], rgb[1], rgb[2]).with_alpha(if i == 2 { 0.62 } else { 1.0 }),
                line_height: [100.0, 30.0, 24.0][i],
                letter_spacing: 0.0,
                max_width: 1200.0,
                max_lines: None,
            }
        })
        .collect();
    #[cfg(feature = "profile")]
    if let Some(controls) = world.get_resource::<profile::Controls>() {
        input.water = controls.water;
        input.reflection = controls.reflection;
    }
}
#[derive(Resource, Default)]
struct Occluded(bool);
fn visibility(mut events: MessageReader<bevy::window::WindowOccluded>, mut hidden: ResMut<Occluded>) {
    for event in events.read() {
        hidden.0 = event.occluded;
    }
}
pub(super) fn animate(world: &mut World) {
    let delta = world.resource::<Time>().delta_secs();
    if world.resource::<WorkbenchState>().playing {
        world.resource_mut::<WorkbenchState>().elapsed += delta;
    }
    let mut input = world.resource::<SceneInput>().clone();
    project(world, &mut input);
    input.visible = !world.resource::<Occluded>().0 && world.query::<&Window>().iter(world).any(|w| w.visible);
    world.resource_mut::<SceneInput>().set_if_neq(input);
}
pub(super) fn fit_target(world: &mut World) {
    let Some(size) = world
        .query::<&Window>()
        .iter(world)
        .next()
        .map(|w| w.physical_size().max(UVec2::ONE))
    else {
        return;
    };
    let Some((extent, pos)) = world
        .query_filtered::<(&ComputedNode, &UiGlobalTransform), With<Anchor>>()
        .iter(world)
        .next()
        .map(|(n, t)| {
            let extent = n.size().as_uvec2().max(UVec2::ONE).min(size);
            let pos = (t.translation - n.size() * 0.5)
                .max(Vec2::ZERO)
                .as_uvec2()
                .min(size - extent);
            (extent, pos)
        })
    else {
        return;
    };
    let mut input = world.resource::<SceneInput>().clone();
    input.geometry = Geometry {
        target_size: size,
        viewport: URect::from_corners(pos, pos + extent),
        ..input.geometry
    };
    project(world, &mut input);
    world.resource_mut::<SceneInput>().set_if_neq(input);
    for mut node in world
        .query_filtered::<&mut ImageNode, With<StageImage>>()
        .iter_mut(world)
    {
        let rect = Some(Rect::from_corners(pos.as_vec2(), (pos + extent).as_vec2()));
        if node.rect != rect {
            node.rect = rect;
        }
    }
}
fn refresh_host(
    activity: Res<SceneActivity>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut backdrops: Query<&mut GlassBackdrop>,
    ui: Query<
        (),
        Or<(
            Changed<Text>,
            Changed<TextColor>,
            Changed<BackgroundColor>,
            Changed<BorderColor>,
            Changed<UiGlobalTransform>,
            Changed<ComputedNode>,
            Changed<ImageNode>,
        )>,
    >,
) {
    if activity.needs_redraw {
        redraw.write(RequestRedraw);
    }
    if activity.changed || !ui.is_empty() {
        for mut backdrop in &mut backdrops {
            backdrop.set_changed();
        }
    }
}
pub(super) fn inspect(world: &mut World) -> Value {
    let Some(s) = scene::inspect(world) else {
        return Value::Null;
    };
    let settings = world.resource::<effects::Settings>();
    let captures=s.captures.iter().map(|c|json!({"layer":c.layer,"active":c.active,"generation":c.generation,"passes":c.passes,"pending":c.pending})).collect::<Vec<_>>();
    let words = s
        .words
        .iter()
        .enumerate()
        .map(|(i, t)| json!({"line":i,"text":t}))
        .collect::<Vec<_>>();
    json!({"waterSize":s.water_size.to_array(),"viewport":s.viewport.to_array(),"sourceCover":format!("{:?}",s.source_cover),"captures":captures,"words":words,
        "budget":{"scale":settings.render_scale,"adaptive":settings.adaptive,"manualFps":settings.manual_fps,"dynamic":settings.dynamic},
        "presentation":{"settled":s.settled,"activity":s.activity,"coverMix":s.cover_mix,"textAlpha":s.text_alpha,"clock":s.clock,"reflectionClock":s.reflection_clock,"renderedClock":s.rendered_clock},
        "textureLimit":world.resource::<RenderDevice>().limits().max_texture_dimension_2d,
        "glassUpdates":world.resource::<bevy_liquid_glass::GlassStatistics>().backdrop_updates,
        "frame":world.resource::<bevy::diagnostic::FrameCount>().0})
}
