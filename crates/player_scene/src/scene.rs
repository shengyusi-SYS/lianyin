//! Shared screen-space renderer. All content and geometry come from the host.
use super::*;
use crate::appearance::{Presentation, Visual};
use crate::capture::{self, CachedCamera, Layer};
use crate::materials::*;
use bevy::{
    asset::RenderAssetUsages,
    camera::{
        RenderTarget, ScalingMode, Viewport,
        primitives::{Aabb, MeshAabb},
        visibility::{NoAutoAabb, RenderLayers},
    },
    core_pipeline::tonemapping::{DebandDither, Tonemapping},
    ecs::system::SystemParam,
    image::ImageSampler,
    mesh::{Indices, PrimitiveTopology},
    platform::time::Instant,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages},
    sprite::Anchor as TextAnchor,
    text::{LetterSpacing, LineBreak, LineHeight, TextBounds, TextLayoutInfo},
};

pub(crate) fn install(app: &mut App) {
    app.add_plugins((
        MaterialPlugin::<CoverMaterial>::default(),
        MaterialPlugin::<Solid>::default(),
        MaterialPlugin::<ContactShadow>::default(),
        MaterialPlugin::<Environment>::default(),
        MaterialPlugin::<ColorField>::default(),
        MaterialPlugin::<Surface>::default(),
        MaterialPlugin::<Reflection>::default(),
        MaterialPlugin::<Composite>::default(),
    ));
    app.init_resource::<Effects>()
        .init_resource::<Appearance>()
        .init_resource::<SceneActivity>();
    capture::install(app);
    app.add_systems(
        Update,
        (
            cleanup_owner,
            refresh_shaders,
            refresh_sources,
            animate.in_set(SceneSystems::Animate),
        )
            .chain(),
    );
    app.add_systems(
        PostUpdate,
        (fit_target, update_output_cameras, publish_activity)
            .chain()
            .in_set(SceneSystems::Geometry)
            .after(bevy::ui::UiSystems::Layout)
            .after(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate)
            .before(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
    );
    app.add_systems(PostUpdate, limit_word_lines.after(bevy::sprite::update_text2d_layout));
    app.add_systems(
        PostUpdate,
        update_output_expected_instances.after(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
    );
}
#[derive(Component)]
struct SceneOwned;
#[derive(Resource)]
struct Mount {
    owner: Entity,
    root: Entity,
}
#[derive(Component)]
pub(super) struct StageCamera;
#[derive(Component)]
struct EnvironmentCamera;
#[derive(Component)]
struct FieldCamera;
#[derive(Component)]
struct FieldMesh;
#[derive(Component)]
struct FrontCamera;
#[derive(Component)]
struct TextCamera;
#[derive(Component)]
struct Sleeve;
#[derive(Component)]
struct Background;
#[derive(Component)]
struct Water;
#[derive(Component)]
struct Contact;
#[derive(Component)]
struct Mirror;
#[derive(Component)]
struct Words {
    capture: bool,
    base: Color,
    max_lines: Option<u32>,
}
#[derive(Resource)]
struct Layers {
    environment: Handle<Image>,
    environment_size: UVec2,
    color_field: Handle<Image>,
    field_material: Handle<ColorField>,
    field_frame: Option<Frame>,
    source_passes: [u64; 2],
    cover: Handle<CoverMaterial>,
    backdrop: Handle<Environment>,
    surface: Handle<Surface>,
    reflection: Handle<Reflection>,
    composite: Handle<Composite>,
    viewport: Vec4,
    width: f32,
    height: f32,
    last_text: Vec<TextRun>,
    last_foreground: Vec<TextRun>,
    text_size: UVec2,
    text_image: Handle<Image>,
    selected_cover: Option<Handle<Image>>,
    cover_visible: bool,
    blank: Handle<Image>,
    normal: Handle<Image>,
    reflection_from: Palette,
    reflection_to: Palette,
    cadence: Timer,
    last_animated_at: Option<Instant>,
    reflection_clock: f32,
    visible: bool,
    output_dirty: bool,
    frame: Frame,
    presentation: Presentation,
}
fn target_image(size: UVec2) -> Image {
    // Scene passes clear their targets on the GPU. Keep only the descriptor on the CPU.
    let mut image = Image::new_uninit(
        Extent3d {
            width: size.x,
            height: size.y,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.texture_descriptor.usage =
        TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST | TextureUsages::RENDER_ATTACHMENT;
    image.sampler = ImageSampler::linear();
    image
}
fn image(world: &mut World, size: UVec2) -> Handle<Image> {
    world.resource_mut::<Assets<Image>>().add(target_image(size))
}
fn projection(width: f32, height: f32) -> Projection {
    Projection::Orthographic(OrthographicProjection {
        scaling_mode: ScalingMode::Fixed { width, height },
        near: 0.1,
        far: 220.0,
        ..OrthographicProjection::default_3d()
    })
}
fn camera() -> Transform {
    Transform::from_xyz(0.0, 0.0, 80.0).looking_at(Vec3::ZERO, Vec3::Y)
}
// These private meshes never change their vertex data or handle. Keep their
// local bounds; normal frustum culling still applies the live GlobalTransform.
fn static_mesh(world: &mut World, source: impl Into<Mesh>) -> (Mesh3d, Aabb, NoAutoAabb) {
    let mesh = source.into();
    let bounds = mesh
        .get_aabb()
        .expect("owned scene primitives have finite 3D positions");
    (
        Mesh3d(world.resource_mut::<Assets<Mesh>>().add(mesh)),
        bounds,
        NoAutoAabb,
    )
}
fn quad(world: &mut World) -> (Mesh3d, Aabb, NoAutoAabb) {
    static_mesh(world, Rectangle::new(1.0, 1.0))
}
fn trapezoid(world: &mut World) -> (Mesh3d, Aabb, NoAutoAabb) {
    let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![
            [-0.34, 0.5, 0.0],
            [0.34, 0.5, 0.0],
            [0.64, -0.5, 0.0],
            [-0.64, -0.5, 0.0],
        ],
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; 4]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
    );
    mesh.insert_indices(Indices::U32(vec![0, 2, 1, 0, 3, 2]));
    static_mesh(world, mesh)
}
fn frame(look: &Appearance, visual: &Visual, rect: Vec4, viewport: Vec2) -> Frame {
    let palette = visual.palette;
    let bob = (visual.clock * 1.1).sin() * 2.2 * visual.activity;
    Frame {
        base: palette.base,
        accent: palette.accent,
        second: palette.second,
        shadow: palette.shadow,
        scene: Vec4::new(visual.clock, palette.dark, 1.0, viewport.x / viewport.y),
        cover: Vec4::new(
            (rect.x + rect.z * 0.5) / viewport.x,
            1.0 - (rect.y + rect.w * 0.5 - bob) / viewport.y,
            rect.z / viewport.y * 0.43,
            rect.z / viewport.x,
        ),
        screen: Vec4::new(viewport.x, viewport.y, (rect.y + rect.w - bob) / viewport.y, 0.0),
        look: Vec4::new(look.glow_strength, 0.0, 0.0, look.wave_strength),
        motion: Vec4::new(visual.activity, visual.cover_mix, visual.text_alpha, 0.0),
    }
}
/// Mount replaces the previous scene. `owner` must remain alive; removing it
/// automatically unmounts on the next Update. Hosts may explicitly unmount first.
pub fn mount(world: &mut World, owner: Entity, input: SceneInput, assets: SceneAssets) -> Handle<Image> {
    unmount(world);
    let root = world
        .spawn((Transform::default(), Visibility::default(), SceneOwned))
        .id();
    let size = input.geometry.target_size.max(UVec2::ONE);
    let target = image(world, size);
    let environment_size = (input.geometry.viewport.size().as_vec2()
        * world.resource::<Effects>().render_scale.clamp(0.1, 1.0))
    .as_uvec2()
    .max(UVec2::ONE);
    let environment = image(world, environment_size);
    let color_field = image(world, environment_size);
    let text_size = input.reflection_size.max(UVec2::ONE);
    let text = image(world, text_size);
    world.insert_resource(SceneOutput {
        image: target.clone(),
        size,
    });
    let look = *world.resource::<Appearance>();
    let presentation = Presentation::new(input.palette);
    let rect = input.geometry.cover;
    let initial = frame(
        &look,
        &presentation.visual,
        Vec4::new(rect.min.x, rect.min.y, rect.width(), rect.height()),
        size.as_vec2(),
    );
    let blank = world.resource_mut::<Assets<Image>>().add(Image::new_fill(
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        bevy::render::render_resource::TextureDimension::D2,
        &[0, 0, 0, 0],
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    ));
    let cover_image = input.cover.clone().unwrap_or_else(|| blank.clone());
    let covers = [cover_image.clone(), cover_image];
    let normal = assets.normal;
    world.spawn((
        SceneOwned,
        ChildOf(root),
        RenderLayers::layer(20),
        Camera3d::default(),
        StageCamera,
        CachedCamera::new(
            Layer::Stage,
            input.geometry.viewport.size().max(UVec2::ONE),
            target.id(),
        ),
        Camera {
            order: -1,
            is_active: input.visible,
            clear_color: Color::BLACK.into(),
            ..default()
        },
        RenderTarget::Image(target.clone().into()),
        camera(),
        projection(size.x as f32, size.y as f32),
        Tonemapping::None,
        DebandDither::Disabled,
        // Both foreground cameras need identical MSAA to share the main target.
        Msaa::Sample4,
    ));
    world.spawn((
        SceneOwned,
        ChildOf(root),
        Camera3d::default(),
        EnvironmentCamera,
        CachedCamera::new(Layer::Sea, environment_size, environment.id()),
        Camera {
            order: -2,
            is_active: false,
            clear_color: Color::BLACK.into(),
            ..default()
        },
        RenderTarget::Image(environment.clone().into()),
        camera(),
        projection(size.x as f32, size.y as f32),
        RenderLayers::layer(21),
        Tonemapping::None,
        DebandDither::Disabled,
        Msaa::Off,
    ));
    world.spawn((
        SceneOwned,
        ChildOf(root),
        Camera3d::default(),
        FieldCamera,
        CachedCamera::new(Layer::Sea, environment_size, color_field.id()),
        Camera {
            order: -4,
            is_active: false,
            clear_color: Color::BLACK.into(),
            ..default()
        },
        RenderTarget::Image(color_field.clone().into()),
        camera(),
        projection(size.x as f32, size.y as f32),
        RenderLayers::layer(23),
        Tonemapping::None,
        DebandDither::Disabled,
        Msaa::Off,
    ));
    world.spawn((
        SceneOwned,
        ChildOf(root),
        RenderLayers::layer(20),
        Camera2d,
        FrontCamera,
        Camera {
            order: 0,
            is_active: input.visible && !input.foreground_text.is_empty(),
            clear_color: bevy::camera::ClearColorConfig::None,
            ..default()
        },
        RenderTarget::Image(target.clone().into()),
        camera(),
        projection(size.x as f32, size.y as f32),
        Msaa::Sample4,
    ));
    world.spawn((
        SceneOwned,
        ChildOf(root),
        Camera2d,
        TextCamera,
        CachedCamera::new(Layer::Text, text_size, text.id()),
        Camera {
            order: -3,
            is_active: false,
            clear_color: Color::NONE.into(),
            ..default()
        },
        RenderTarget::Image(text.clone().into()),
        RenderLayers::layer(22),
        Msaa::Off,
    ));
    let plane = quad(world);
    let cover = world.resource_mut::<Assets<CoverMaterial>>().add(CoverMaterial {
        texture: covers[0].clone(),
        alternate: covers[1].clone(),
        params: Vec4::ZERO,
    });
    let boxmesh = static_mesh(world, Cuboid::new(1.002, 1.002, 0.009));
    let back = world.resource_mut::<Assets<Solid>>().add(Solid {
        color: LinearRgba::new(0.006, 0.004, 0.003, 1.0),
    });
    let sleeve = world
        .spawn((
            SceneOwned,
            ChildOf(root),
            RenderLayers::layer(20),
            Transform::default(),
            Visibility::default(),
            Sleeve,
            Name::new("scene-cover-source"),
        ))
        .id();
    world.spawn((
        SceneOwned,
        RenderLayers::layer(20),
        boxmesh,
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
        MeshMaterial3d(back),
        Transform::from_xyz(0.0, 0.0, -0.0045),
        ChildOf(sleeve),
    ));
    world.spawn((
        SceneOwned,
        RenderLayers::layer(20),
        plane.clone(),
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
        MeshMaterial3d(cover.clone()),
        Transform::from_xyz(0.0, 0.0, 0.0006),
        ChildOf(sleeve),
        Name::new("design-cover-3d"),
    ));
    let backdrop = world.resource_mut::<Assets<Environment>>().add(Environment {
        frame: initial,
        color_field: color_field.clone(),
    });
    let field_material = world
        .resource_mut::<Assets<ColorField>>()
        .add(ColorField { frame: initial });
    world.spawn((
        SceneOwned,
        ChildOf(root),
        plane.clone(),
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
        MeshMaterial3d(field_material.clone()),
        Transform::default(),
        RenderLayers::layer(23),
        FieldMesh,
    ));
    world.spawn((
        SceneOwned,
        ChildOf(root),
        plane.clone(),
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
        MeshMaterial3d(backdrop.clone()),
        Transform::default(),
        RenderLayers::layer(21),
        Background,
    ));
    let shadow = world.resource_mut::<Assets<ContactShadow>>().add(ContactShadow {
        color: LinearRgba::new(0.008, 0.01, 0.014, 1.0),
    });
    world.spawn((
        SceneOwned,
        ChildOf(root),
        plane.clone(),
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
        MeshMaterial3d(shadow),
        Transform::default(),
        RenderLayers::layer(21),
        Contact,
    ));
    let surface = world.resource_mut::<Assets<Surface>>().add(Surface {
        frame: initial,
        normal: normal.clone(),
    });
    world.spawn((
        SceneOwned,
        ChildOf(root),
        plane.clone(),
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
        MeshMaterial3d(surface.clone()),
        Transform::default(),
        RenderLayers::layer(21),
        Water,
    ));
    let reflection = world.resource_mut::<Assets<Reflection>>().add(Reflection {
        frame: initial,
        cover: covers[0].clone(),
        normal: normal.clone(),
        alternate: covers[1].clone(),
        words: text.clone(),
    });
    let sea_mesh = trapezoid(world);
    world.spawn((
        SceneOwned,
        ChildOf(root),
        sea_mesh,
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
        MeshMaterial3d(reflection.clone()),
        Transform::default(),
        RenderLayers::layer(21),
        Mirror,
        Name::new("scene-sea-reflection"),
    ));
    let composite = world.resource_mut::<Assets<Composite>>().add(Composite {
        viewport: Vec4::new(0.0, 0.0, size.x as f32, size.y as f32),
        texture: environment.clone(),
    });
    world.spawn((
        SceneOwned,
        ChildOf(root),
        RenderLayers::layer(20),
        plane,
        bevy::light::NotShadowCaster,
        bevy::light::NotShadowReceiver,
        MeshMaterial3d(composite.clone()),
        Transform::default(),
        Name::new("scene-environment-composite"),
    ));
    world.insert_resource(Layers {
        environment,
        environment_size,
        color_field,
        field_material,
        field_frame: None,
        source_passes: [0; 2],
        cover,
        backdrop,
        surface,
        reflection,
        composite,
        viewport: Vec4::ZERO,
        width: 0.0,
        height: 0.0,
        last_text: Vec::new(),
        last_foreground: Vec::new(),
        text_size,
        text_image: text,
        selected_cover: input.cover.clone(),
        cover_visible: input.cover_visible,
        blank,
        normal,
        reflection_from: input.palette,
        reflection_to: input.palette,
        cadence: Timer::from_seconds(1.0 / 45.0, TimerMode::Repeating),
        last_animated_at: None,
        reflection_clock: 0.0,
        visible: true,
        output_dirty: true,
        frame: initial,
        presentation,
    });
    world.insert_resource(Mount { owner, root });
    world.insert_resource(input);
    // Keep these few offscreen meshes on Android's direct GPU draw path.
    // Adreno/Vulkan can submit the indirect transparent passes without visible
    // output, while the same scene renders correctly with NoIndirectDrawing.
    #[cfg(target_os = "android")]
    {
        let cameras: Vec<_> = world
            .query_filtered::<Entity, (With<SceneOwned>, With<Camera3d>)>()
            .iter(world)
            .collect();
        for entity in cameras {
            world.entity_mut(entity).insert(bevy::render::view::NoIndirectDrawing);
        }
    }
    target
}
/// Query metadata belongs to the scheduled system, including across scene
/// unmount/remount. QueryState refreshes its matches when new entities appear.
pub(crate) struct AnimateQueries {
    owned_cameras: QueryState<&'static mut Camera, With<SceneOwned>>,
    environment_caches: QueryState<&'static mut CachedCamera, With<EnvironmentCamera>>,
    words: QueryState<(&'static Words, &'static mut TextColor)>,
    field_caches: QueryState<&'static mut CachedCamera, With<FieldCamera>>,
    sleeve_visibility: QueryState<&'static mut Visibility, With<Sleeve>>,
    sleeve_transforms: QueryState<&'static mut Transform, With<Sleeve>>,
    backgrounds: QueryState<&'static mut Transform, Or<(With<Background>, With<FieldMesh>)>>,
    water: QueryState<(&'static mut Transform, &'static mut Visibility), With<Water>>,
    contacts: QueryState<(&'static mut Transform, &'static mut Visibility), With<Contact>>,
    mirrors: QueryState<(&'static mut Transform, &'static mut Visibility), With<Mirror>>,
    composites: QueryState<(&'static mut Transform, &'static MeshMaterial3d<Composite>), With<Mesh3d>>,
    pending_sources: QueryState<&'static CachedCamera, Or<(With<FieldCamera>, With<TextCamera>)>>,
    text_caches: QueryState<&'static CachedCamera, With<TextCamera>>,
    field_sources: QueryState<&'static CachedCamera, With<FieldCamera>>,
    cached_cameras: QueryState<(&'static mut Camera, &'static mut CachedCamera), Without<StageCamera>>,
    output_cameras: QueryState<(&'static mut Camera, Has<FrontCamera>), Or<(With<StageCamera>, With<FrontCamera>)>>,
    environment_cameras: QueryState<&'static Camera, With<EnvironmentCamera>>,
}

impl FromWorld for AnimateQueries {
    fn from_world(world: &mut World) -> Self {
        Self {
            owned_cameras: world.query_filtered(),
            environment_caches: world.query_filtered(),
            words: world.query(),
            field_caches: world.query_filtered(),
            sleeve_visibility: world.query_filtered(),
            sleeve_transforms: world.query_filtered(),
            backgrounds: world.query_filtered(),
            water: world.query_filtered(),
            contacts: world.query_filtered(),
            mirrors: world.query_filtered(),
            composites: world.query_filtered(),
            pending_sources: world.query_filtered(),
            text_caches: world.query_filtered(),
            field_sources: world.query_filtered(),
            cached_cameras: world.query_filtered(),
            output_cameras: world.query_filtered(),
            environment_cameras: world.query_filtered(),
        }
    }
}

pub(crate) fn animate(world: &mut World, mut queries: Local<AnimateQueries>) {
    animate_at(world, &mut queries, Instant::now);
}

fn animate_at(world: &mut World, queries: &mut AnimateQueries, now: impl FnOnce() -> Instant) {
    if !world.contains_resource::<Layers>() {
        return;
    }
    let visible = world.resource::<SceneInput>().visible;
    let root = world.resource::<Mount>().root;
    if let Some(mut visibility) = world.get_mut::<Visibility>(root) {
        visibility.set_if_neq(if visible {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    if !visible {
        for mut camera in queries.owned_cameras.iter_mut(world) {
            if camera.is_active {
                camera.is_active = false;
            }
        }
        if world.resource::<Layers>().visible {
            let mut layers = world.resource_mut::<Layers>();
            layers.visible = false;
            layers.last_animated_at = None;
        }
        return;
    }
    // Layout owns the viewport. Do not turn the real targets into a dummy 1px
    // scene before its first layout, or acknowledge that transient render.
    if world.resource::<Layers>().viewport.z < 1.0 {
        return;
    }
    let input = world.resource::<SceneInput>().clone();
    let (show_water, show_reflection) = (input.water, input.reflection);
    let options = *world.resource::<Effects>();
    let mut layers = world.remove_resource::<Layers>().expect("mounted scene owns layers");
    // Derive motion and its next deadline from the same current sample.
    // Bevy's real clock can carry a render timestamp from before the wait.
    let elapsed = if world.contains_resource::<capture::CaptureWake>() {
        let at = now();
        layers
            .last_animated_at
            .replace(at)
            .map_or(Duration::ZERO, |previous| at.saturating_duration_since(previous))
    } else {
        world.resource::<Time<Real>>().delta()
    };
    let delta = elapsed.as_secs_f32();
    layers.visible = true;
    let look = *world.resource::<Appearance>();
    if layers.cover_visible != input.cover_visible {
        layers.cover_visible = input.cover_visible;
        layers.output_dirty = true;
        for mut cache in queries.environment_caches.iter_mut(world) {
            cache.invalidate();
        }
    }
    let cover_changed = layers.selected_cover != input.cover;
    if cover_changed {
        let prior = world
            .resource::<Assets<CoverMaterial>>()
            .get(&layers.cover)
            .expect("owned cover");
        let from = if prior.params.y >= 0.5 {
            prior.alternate.clone()
        } else {
            prior.texture.clone()
        };
        let to = input.cover.clone().unwrap_or_else(|| layers.blank.clone());
        // A first decoded cover has no prior image to blend from. Sampling
        // the blank texture would turn it into a half-second black flash.
        let from = if layers.selected_cover.is_none() || input.cover.is_none() {
            to.clone()
        } else {
            from
        };
        let mut covers = world.resource_mut::<Assets<CoverMaterial>>();
        let mut material = covers.get_mut(&layers.cover).expect("owned cover");
        material.texture = from.clone();
        material.alternate = to.clone();
        drop(material);
        drop(covers);
        let mut mirrors = world.resource_mut::<Assets<Reflection>>();
        let mut material = mirrors.get_mut(&layers.reflection).expect("owned reflection");
        material.cover = from;
        material.alternate = to;
        layers.selected_cover = input.cover.clone();
        layers.reflection_from = layers
            .reflection_from
            .interpolate(layers.reflection_to, layers.presentation.visual.cover_mix);
        layers.reflection_to = input.palette;
        layers.output_dirty = true;
    } else if input.palette != layers.reflection_to {
        // Theme changes must retain immediate contrast.
        layers.reflection_from = input.palette;
        layers.reflection_to = input.palette;
    }
    let interval = Duration::from_secs_f32(1.0 / options.manual_fps.clamp(1.0, 120.0));
    let rate_changed = layers.cadence.duration() != interval;
    if rate_changed {
        layers.cadence.set_duration(interval);
        layers.cadence.reset();
    }
    layers.cadence.tick(elapsed);
    let due = options.adaptive || rate_changed || layers.cadence.just_finished();
    let size_changed = layers.width != layers.viewport.z || layers.height != layers.viewport.w;
    let text_changed = layers.last_text != input.reflected_text
        || layers.last_foreground != input.foreground_text
        || size_changed
        || layers.text_size != input.reflection_size.max(UVec2::ONE);
    let width = layers.viewport.z.max(1.0);
    let height = layers.viewport.w.max(1.0);
    layers.presentation.update(
        cover_changed,
        text_changed,
        input.palette,
        input.playing,
        options.dynamic && layers.visible,
        delta,
        &look,
    );
    let visual = layers.presentation.visual;
    let r = input.geometry.cover;
    let rect = Vec4::new(r.min.x, r.min.y, r.width(), r.height());
    // Hold only motion phase between samples. Layout, content and palette
    // changes must remain immediate even when the manual budget is 1 FPS.
    let sampled = if due || text_changed || size_changed {
        layers.reflection_clock = visual.reflection_clock;
        visual
    } else {
        Visual {
            clock: layers.frame.scene.x,
            ..visual
        }
    };
    let f = frame(&look, &sampled, rect, Vec2::new(width, height));
    let reflection_palette = layers
        .reflection_from
        .interpolate(layers.reflection_to, visual.cover_mix);
    let reflection_frame = Frame {
        base: reflection_palette.base,
        accent: reflection_palette.accent,
        second: reflection_palette.second,
        shadow: reflection_palette.shadow,
        scene: Vec4::new(layers.reflection_clock, f.scene.y, f.scene.z, f.scene.w),
        ..f
    };
    let scale = input.geometry.detail_scale;
    if text_changed {
        replace_words(world, &input, &mut layers);
    }
    for (label, mut color) in queries.words.iter_mut(world) {
        if !label.capture {
            color.set_if_neq(TextColor(label.base.with_alpha(label.base.alpha() * visual.text_alpha)));
        }
    }
    let dirty = f != layers.frame || cover_changed || text_changed;
    if dirty {
        world
            .resource_mut::<Assets<Reflection>>()
            .get_mut(&layers.reflection)
            .expect("owned reflection")
            .frame = reflection_frame;
        world
            .resource_mut::<Assets<Surface>>()
            .get_mut(&layers.surface)
            .expect("owned water")
            .frame = f;
        for mut cache in queries.environment_caches.iter_mut(world) {
            cache.invalidate();
        }
        layers.frame = f;
        layers.output_dirty = true;
    }
    // The backdrop shader does not consume wave time or transition motion.
    // This camera also captures the animated cover, so its cache invalidation
    // above remains necessary even when this particular material stays unchanged.
    let environment_frame = Frame {
        scene: Vec4::new(0.0, f.scene.y, 0.0, f.scene.w),
        screen: Vec4::new(f.screen.x, f.screen.y, 0.0, 0.0),
        look: Vec4::new(f.look.x, 0.0, 0.0, 0.0),
        motion: Vec4::ZERO,
        ..f
    };
    if world
        .resource::<Assets<Environment>>()
        .get(&layers.backdrop)
        .expect("owned environment")
        .frame
        != environment_frame
    {
        world
            .resource_mut::<Assets<Environment>>()
            .get_mut(&layers.backdrop)
            .expect("owned environment")
            .frame = environment_frame;
    }
    // The expensive colour field depends on palette/viewport, never on wave time.
    let field_frame = Frame {
        scene: Vec4::new(0.0, f.scene.y, 0.0, f.scene.w),
        cover: Vec4::ZERO,
        screen: Vec4::new(width, height, 0.0, 0.0),
        motion: Vec4::ZERO,
        look: Vec4::ZERO,
        ..f
    };
    if layers.field_frame != Some(field_frame) {
        world
            .resource_mut::<Assets<ColorField>>()
            .get_mut(&layers.field_material)
            .expect("owned colour field")
            .frame = field_frame;
        for mut cache in queries.field_caches.iter_mut(world) {
            cache.invalidate();
        }
        layers.field_frame = Some(field_frame);
    }
    let cover_params = Vec4::new(f.scene.x, visual.cover_mix, visual.activity, 0.0);
    if world
        .resource::<Assets<CoverMaterial>>()
        .get(&layers.cover)
        .is_some_and(|m| m.params != cover_params)
    {
        world
            .resource_mut::<Assets<CoverMaterial>>()
            .get_mut(&layers.cover)
            .expect("owned cover")
            .params = cover_params;
        layers.output_dirty = true;
    }
    let bob = (f.scene.x * 1.1).sin() * 2.2 * visual.activity;
    // Enabled pieces still inherit the scene root's keepalive visibility.
    for mut visibility in queries.sleeve_visibility.iter_mut(world) {
        visibility.set_if_neq(if input.cover.is_some() && input.cover_visible {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    for mut t in queries.sleeve_transforms.iter_mut(world) {
        t.set_if_neq(
            Transform::from_xyz(
                rect.x + rect.z * 0.5 - width * 0.5,
                height * 0.5 - rect.y - rect.w * 0.5 + bob,
                0.0,
            )
            .with_rotation(Quat::from_euler(EulerRot::XYZ, 0.018, -0.075, -0.004))
            .with_scale(Vec3::new(rect.z, rect.z, 1.0)),
        );
    }
    for mut t in queries.backgrounds.iter_mut(world) {
        t.set_if_neq(Transform::from_xyz(0.0, 0.0, -4.0).with_scale(Vec3::new(width, height, 1.0)));
    }
    for (mut t, mut v) in queries.water.iter_mut(world) {
        t.set_if_neq(Transform::from_xyz(0.0, -height * 0.14, -1.2).with_scale(Vec3::new(
            width + 2.0,
            height * 0.72,
            1.0,
        )));
        v.set_if_neq(if show_water {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    for (mut t, mut v) in queries.contacts.iter_mut(world) {
        t.set_if_neq(
            Transform::from_xyz(
                rect.x + rect.z * 0.5 - width * 0.5 + 18.0 * scale,
                height * 0.5 - (rect.y + rect.w + 14.0 * scale),
                -0.5,
            )
            .with_rotation(Quat::from_rotation_z(-0.025))
            .with_scale(Vec3::new(rect.z * (1.34 + bob.max(0.0) * 0.01), rect.w * 0.24, 1.0)),
        );
        v.set_if_neq(if input.cover.is_some() && input.cover_visible {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
    for (mut t, mut visibility) in queries.mirrors.iter_mut(world) {
        visibility.set_if_neq(if show_reflection {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
        let reflection_width = crate::reflection_width(Vec2::new(width, height));
        t.set_if_neq(Transform::from_xyz(0.0, -height * 0.14, -1.0).with_scale(Vec3::new(
            reflection_width,
            height * 0.72,
            1.0,
        )));
    }
    for (mut t, _) in queries.composites.iter_mut(world) {
        t.set_if_neq(Transform::from_xyz(0.0, 0.0, -100.0).with_scale(Vec3::new(width, height, 1.0)));
    }
    // Dependent captures refresh until the actual text/field passes are ready.
    let source_pending = queries.pending_sources.iter(world).any(CachedCamera::pending);
    let source_passes = [
        queries.text_caches.iter(world).next().map_or(0, CachedCamera::passes),
        queries.field_sources.iter(world).next().map_or(0, CachedCamera::passes),
    ];
    if source_pending || source_passes != layers.source_passes {
        layers.source_passes = source_passes;
        for mut cache in queries.environment_caches.iter_mut(world) {
            cache.invalidate();
        }
    }
    for (mut camera, mut cache) in queries.cached_cameras.iter_mut(world) {
        let active = layers.visible && cache.needs_pass();
        if camera.is_active != active {
            camera.is_active = active;
        }
    }
    for (mut camera, foreground) in queries.output_cameras.iter_mut(world) {
        if !foreground {
            continue;
        }
        let active = layers.visible && !input.foreground_text.is_empty();
        if camera.is_active != active {
            camera.is_active = active;
        }
    }
    layers.output_dirty |= queries.environment_cameras.iter(world).any(|c| c.is_active);
    layers.last_text = input.reflected_text;
    layers.last_foreground = input.foreground_text;
    layers.width = width;
    layers.height = height;
    world.insert_resource(layers);
}

// Cache the completed stage, independently of the native UI camera. Decide
// after final layout but before visibility checking, so a reactivated camera
// can actually see its meshes on the same frame.
fn update_output_cameras(
    input: Option<Res<SceneInput>>,
    output: Option<Res<SceneOutput>>,
    layers: Option<Res<Layers>>,
    mut stage: Query<(&mut Camera, &mut CachedCamera), With<StageCamera>>,
    environment: Query<&CachedCamera, (With<EnvironmentCamera>, Without<StageCamera>)>,
    mut last_environment_passes: Local<u64>,
    mut last_clip_from_view: Local<Option<Mat4>>,
) {
    let (Some(input), Some(output), Some(layers)) = (input, output, layers) else {
        return;
    };
    if !layers.visible {
        return;
    }
    let passes = environment.iter().map(CachedCamera::passes).sum();
    let source_advanced = *last_environment_passes != passes;
    let source_pending = environment.iter().any(CachedCamera::pending);
    let dirty = layers.output_dirty || input.is_changed() || source_advanced;
    *last_environment_passes = passes;
    for (mut camera, mut cache) in &mut stage {
        cache.retarget(input.geometry.viewport.size().max(UVec2::ONE), output.image.id());
        let clip_from_view = camera.clip_from_view();
        if dirty || *last_clip_from_view != Some(clip_from_view) {
            cache.invalidate();
        }
        *last_clip_from_view = Some(clip_from_view);
        // The workbench can draw additional foreground text into this target.
        // Preserve its clear/redraw pair; production foreground is native UI.
        // Reuse the previous stage while a new sea capture is in flight. A
        // completed source also permits progress under continuous/adaptive
        // invalidation, where there may always be a newer generation pending.
        let source_ready = !source_pending || source_advanced || cache.passes() == 0;
        let active = !input.foreground_text.is_empty() || (source_ready && cache.needs_pass());
        if camera.is_active != active {
            camera.is_active = active;
        }
    }
}

fn update_output_expected_instances(
    mut stages: Query<(&Camera, &bevy::camera::visibility::VisibleEntities, &mut CachedCamera), With<StageCamera>>,
) {
    for (camera, visible, mut cache) in &mut stages {
        if camera.is_active {
            // Use the engine's actual per-view culling result. Counting only
            // hierarchy visibility would keep offscreen covers pending forever.
            cache.expect_instances(visible.get(std::any::TypeId::of::<Mesh3d>()).len() as u64);
        }
    }
}

#[derive(SystemParam)]
struct TargetQueries<'w, 's> {
    projections: ParamSet<
        'w,
        's,
        (
            Query<'w, 's, (&'static mut Camera, &'static mut Projection), Or<(With<StageCamera>, With<FrontCamera>)>>,
            Query<'w, 's, &'static mut Projection, Or<(With<EnvironmentCamera>, With<FieldCamera>)>>,
        ),
    >,
    targets: Query<
        'w,
        's,
        (Has<FieldCamera>, &'static mut RenderTarget, &'static mut CachedCamera),
        Or<(With<FieldCamera>, With<EnvironmentCamera>)>,
    >,
}

fn fit_target(
    input: Option<Res<SceneInput>>,
    output: Option<ResMut<SceneOutput>>,
    layers: Option<ResMut<Layers>>,
    effects: Res<Effects>,
    mut images: ResMut<Assets<Image>>,
    mut composites: ResMut<Assets<Composite>>,
    mut environments: ResMut<Assets<Environment>>,
    mut queries: TargetQueries,
) {
    let (Some(input), Some(mut output), Some(mut layers)) = (input, output, layers) else {
        return;
    };
    if !input.visible {
        return;
    }
    let geometry = input.geometry;
    let size = geometry.target_size.max(UVec2::ONE);
    let extent = geometry.viewport.size().max(UVec2::ONE).min(size);
    let pos = geometry.viewport.min.min(size - extent);
    if output.size != size {
        images
            .get_mut(&output.image)
            .expect("mounted scene owns output image")
            .resize(Extent3d {
                width: size.x,
                height: size.y,
                depth_or_array_layers: 1,
            });
        output.size = size;
    }
    let rect = Vec4::new(pos.x as f32, pos.y as f32, extent.x as f32, extent.y as f32);
    if layers.viewport != rect {
        for (mut camera, mut projection_value) in &mut queries.projections.p0() {
            camera.viewport = Some(Viewport {
                physical_position: pos,
                physical_size: extent,
                ..default()
            });
            *projection_value = projection(extent.x as f32, extent.y as f32);
        }
        for mut projection_value in &mut queries.projections.p1() {
            *projection_value = projection(extent.x as f32, extent.y as f32);
        }
        composites
            .get_mut(&layers.composite)
            .expect("mounted scene owns composite")
            .viewport = rect;
        layers.viewport = rect;
        layers.output_dirty = true;
        for (field, _, mut cache) in &mut queries.targets {
            if !field {
                cache.invalidate();
            }
        }
    }
    let scale = effects.render_scale.clamp(0.1, 1.0);
    let env_size = (extent.as_vec2() * scale).as_uvec2().max(UVec2::ONE);
    if layers.environment_size != env_size {
        // New identities also refresh dependent material bindings after resize.
        let environment = images.add(target_image(env_size));
        let color_field = images.add(target_image(env_size));
        composites.get_mut(&layers.composite).expect("owned composite").texture = environment.clone();
        environments
            .get_mut(&layers.backdrop)
            .expect("owned environment")
            .color_field = color_field.clone();
        for (field, mut target, mut cache) in &mut queries.targets {
            let next = if field { &color_field } else { &environment };
            *target = RenderTarget::Image(next.clone().into());
            cache.retarget(env_size, next.id());
        }
        layers.environment = environment;
        layers.color_field = color_field;
        layers.output_dirty = true;
        layers.environment_size = env_size;
    }
}
pub fn inspect(world: &mut World) -> Option<SceneStats> {
    let l = world.get_resource::<Layers>()?;
    let m = world.resource::<Assets<CoverMaterial>>().get(&l.cover)?;
    let v = l.presentation.visual;
    let mut stats = SceneStats {
        water_size: l.environment_size,
        viewport: UVec2::new(l.viewport.z as u32, l.viewport.w as u32),
        source_cover: if m.params.y >= 0.5 {
            m.alternate.id()
        } else {
            m.texture.id()
        },
        captures: Vec::new(),
        words: l.last_text.iter().map(|t| t.text.clone()).collect(),
        settled: l.presentation.settled(),
        activity: v.activity,
        cover_mix: v.cover_mix,
        text_alpha: v.text_alpha,
        clock: v.clock,
        reflection_clock: v.reflection_clock,
        rendered_clock: l.frame.scene.x,
    };
    stats.captures = world
        .query::<(
            Has<TextCamera>,
            Has<FieldCamera>,
            Has<StageCamera>,
            &Camera,
            &CachedCamera,
        )>()
        .iter(world)
        .map(|(text, field, stage, c, k)| CaptureStats {
            layer: if text {
                "text"
            } else if field {
                "background"
            } else if stage {
                "output"
            } else {
                "environment"
            },
            active: c.is_active,
            generation: k.generation(),
            passes: k.passes(),
            pending: k.pending(),
        })
        .collect();
    Some(stats)
}

fn refresh_shaders(
    mut events: MessageReader<AssetEvent<Shader>>,
    assets: Res<AssetServer>,
    mut cameras: Query<&mut CachedCamera, Or<(With<EnvironmentCamera>, With<FieldCamera>)>>,
) {
    if events.read().any(|event| matches!(event,AssetEvent::Modified{id} if assets.get_path(*id).is_some_and(|path|path.path().starts_with(SHADER_DIR)))) {
        for mut cache in &mut cameras {cache.invalidate();}
    }
}

fn refresh_sources(
    mut events: MessageReader<AssetEvent<Image>>,
    mut layers: Option<ResMut<Layers>>,
    covers: Res<Assets<CoverMaterial>>,
    mut cameras: Query<&mut CachedCamera, With<EnvironmentCamera>>,
) {
    let changed = events
        .read()
        .filter_map(|e| match e {
            AssetEvent::Added { id } | AssetEvent::Modified { id } => Some(*id),
            _ => None,
        })
        .collect::<Vec<_>>();
    let Some(layers) = layers.as_mut() else {
        return;
    };
    let Some(cover) = covers.get(&layers.cover) else {
        return;
    };
    if changed
        .iter()
        .any(|id| *id == cover.texture.id() || *id == cover.alternate.id() || *id == layers.normal.id())
    {
        layers.output_dirty = true;
        for mut cache in &mut cameras {
            cache.invalidate();
        }
    }
}

/// Explicitly invalidates the cached environment after debug layer changes.
pub fn invalidate_environment(world: &mut World) {
    for mut cache in world
        .query_filtered::<&mut CachedCamera, With<EnvironmentCamera>>()
        .iter_mut(world)
    {
        cache.invalidate();
    }
}

fn publish_activity(
    cameras: Query<&CachedCamera>,
    outputs: Query<&Camera, With<StageCamera>>,
    effects: Res<Effects>,
    layers: Option<ResMut<Layers>>,
    wake: Option<Res<capture::CaptureWake>>,
    mut activity: ResMut<SceneActivity>,
) {
    let pending = cameras.iter().any(CachedCamera::pending);
    let output_active = outputs.iter().any(|camera| camera.is_active);
    let next = if let Some(mut layers) = layers {
        let next = SceneActivity {
            needs_redraw: layers.visible
                && (effects.dynamic && effects.adaptive
                    || !layers.presentation.settled()
                    || (wake.is_none() && (pending || layers.output_dirty))),
            frame_interval: (wake.is_none() && layers.visible && effects.dynamic && !effects.adaptive)
                .then(|| Duration::from_secs_f32(1.0 / effects.manual_fps.clamp(1.0, 120.0))),
            next_sample_at: (wake.is_some() && layers.visible && effects.dynamic && !effects.adaptive)
                .then(|| layers.last_animated_at.map(|at| at + layers.cadence.remaining()))
                .flatten(),
            changed: layers.visible && output_active,
        };
        if layers.output_dirty {
            layers.output_dirty = false;
        }
        next
    } else {
        SceneActivity::default()
    };
    activity.set_if_neq(next);
}

fn cleanup_owner(mount: Option<Res<Mount>>, entities: Query<()>, mut commands: Commands) {
    if mount.is_some_and(|mount| !entities.contains(mount.owner)) {
        commands.queue(unmount);
    }
}
/// Releases owned cameras, text, meshes and strong asset handles. Plugins remain
/// installed so the next route entry can mount without re-registering pipelines.
pub fn unmount(world: &mut World) {
    if let Some(mount) = world.remove_resource::<Mount>() {
        world.despawn(mount.root);
    }
    world.remove_resource::<Layers>();
    world.remove_resource::<SceneOutput>();
    world.remove_resource::<SceneInput>();
    if let Some(mut activity) = world.get_resource_mut::<SceneActivity>() {
        *activity = SceneActivity::default();
    }
}

fn replace_words(world: &mut World, input: &SceneInput, layers: &mut Layers) {
    let size = input.reflection_size.max(UVec2::ONE);
    if size != layers.text_size {
        let text = image(world, size);
        world
            .resource_mut::<Assets<Reflection>>()
            .get_mut(&layers.reflection)
            .expect("owned reflection")
            .words = text.clone();
        for (mut target, mut cache) in world
            .query_filtered::<(&mut RenderTarget, &mut CachedCamera), With<TextCamera>>()
            .iter_mut(world)
        {
            *target = RenderTarget::Image(text.clone().into());
            cache.retarget(size, text.id());
        }
        layers.text_image = text;
        layers.text_size = size;
    }
    for entity in world
        .query_filtered::<Entity, With<Words>>()
        .iter(world)
        .collect::<Vec<_>>()
    {
        world.despawn(entity);
    }
    let root = world.resource::<Mount>().root;
    for (capture, runs, extent) in [
        (
            false,
            &input.foreground_text,
            Vec2::new(layers.viewport.z, layers.viewport.w),
        ),
        (true, &input.reflected_text, size.as_vec2()),
    ] {
        for run in runs {
            let x = run.position.x + if capture { run.max_width } else { 0.0 };
            let transform = Transform::from_xyz(x - extent.x * 0.5, extent.y * 0.5 - run.position.y, 1.0)
                .with_scale(Vec3::new(if capture { -1.0 } else { 1.0 }, 1.0, 1.0));
            world.spawn((
                Text2d::new(run.text.clone()),
                run.font.clone(),
                TextColor(run.color),
                LineHeight::Px(run.line_height),
                LetterSpacing::Px(run.letter_spacing),
                TextLayout::new(
                    Justify::Left,
                    if run.max_lines.is_some() {
                        LineBreak::WordOrCharacter
                    } else {
                        LineBreak::WordBoundary
                    },
                ),
                TextBounds::new_horizontal(run.max_width),
                TextAnchor::TOP_LEFT,
                transform,
                RenderLayers::layer(if capture { 22 } else { 20 }),
                Words {
                    capture,
                    base: run.color,
                    max_lines: run.max_lines,
                },
                SceneOwned,
                ChildOf(root),
            ));
        }
    }
    for mut cache in world
        .query_filtered::<&mut CachedCamera, With<TextCamera>>()
        .iter_mut(world)
    {
        cache.set_empty(input.reflected_text.iter().all(|r| r.text.is_empty()));
        cache.invalidate();
    }
    layers.output_dirty = true;
}

// Bevy 0.20's Text2d pipeline ignores TextBounds.height. Limit its shaped
// glyphs by native line index after layout, before render extraction. Keep the
// source text and top-left anchor intact; unlimited lyric runs are untouched.
fn limit_word_lines(mut words: Query<(&Words, &mut TextLayoutInfo), Changed<TextLayoutInfo>>) {
    for (word, mut layout) in &mut words {
        if let Some(limit) = word.max_lines
            && layout.glyphs.iter().any(|glyph| glyph.line_index >= limit)
        {
            layout.glyphs.retain(|glyph| glyph.line_index < limit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;

    #[test]
    fn target_and_owner_systems_declare_nonexclusive_access() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        let mut target = IntoSystem::into_system(fit_target);
        assert!(!target.initialize(&mut world).is_exclusive());
        let mut cleanup = IntoSystem::into_system(cleanup_owner);
        assert!(!cleanup.initialize(&mut world).is_exclusive());
        let mut activity = IntoSystem::into_system(publish_activity);
        assert!(!activity.initialize(&mut world).is_exclusive());
    }

    #[test]
    fn equivalent_target_projection_preserves_output_and_layer_change_ticks() {
        let mut world = scene_world();
        let owner = world.spawn_empty().id();
        mount(
            &mut world,
            owner,
            SceneInput::default(),
            SceneAssets {
                normal: Handle::default(),
            },
        );
        world.run_system_cached(fit_target).unwrap();
        let output_tick = world.get_resource_ref::<SceneOutput>().unwrap().last_changed();
        let layer_tick = world.get_resource_ref::<Layers>().unwrap().last_changed();
        world.clear_trackers();
        world.run_system_cached(fit_target).unwrap();
        assert_eq!(
            world.get_resource_ref::<SceneOutput>().unwrap().last_changed(),
            output_tick
        );
        assert_eq!(world.get_resource_ref::<Layers>().unwrap().last_changed(), layer_tick);

        world.resource_mut::<SceneInput>().geometry.target_size = UVec2::new(800, 600);
        world.run_system_cached(fit_target).unwrap();
        assert_eq!(world.resource::<SceneOutput>().size, UVec2::new(800, 600));
        assert_ne!(
            world.get_resource_ref::<SceneOutput>().unwrap().last_changed(),
            output_tick
        );
    }

    // Substitute only GPU completion; mounting, cadence, target changes and
    // camera decisions run through their actual production systems below.
    fn complete_active_passes(world: &mut World) {
        for (camera, cache) in world.query::<(&Camera, &CachedCamera)>().iter(world) {
            if camera.is_active {
                cache.record_pass();
            }
        }
    }

    // T1: real Bevy CPU frustum culling feeds the production output counter;
    // no GPU or precomputed visible-list replacement is used for this handoff.
    #[test]
    fn output_expected_instances_follow_actual_camera_culling() {
        use bevy::camera::visibility::{VisibilityClass, VisibleEntities};
        bevy::tasks::ComputeTaskPool::get_or_init(bevy::tasks::TaskPool::default);
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        let mut cache = CachedCamera::new(Layer::Stage, UVec2::ONE, Handle::<Image>::default().id());
        cache.expect_instances(2);
        let generation = cache.generation();
        let stage = world
            .spawn((
                StageCamera,
                Camera::default(),
                RenderLayers::layer(20),
                projection(2.0, 2.0).compute_frustum(&GlobalTransform::from_translation(Vec3::new(0.0, 0.0, 2.0))),
                VisibleEntities::default(),
                cache,
            ))
            .id();
        let mut inside = Entity::PLACEHOLDER;
        let mut outside = Entity::PLACEHOLDER;
        for x in [0.0, 10.0] {
            let mut class = VisibilityClass::default();
            class.0.push(std::any::TypeId::of::<Mesh3d>());
            let mesh = static_mesh(&mut world, Cuboid::new(0.2, 0.2, 0.2));
            let entity = world
                .spawn((
                    mesh,
                    InheritedVisibility::VISIBLE,
                    ViewVisibility::HIDDEN,
                    class,
                    RenderLayers::layer(20),
                    GlobalTransform::from_translation(Vec3::new(x, 0.0, 0.5)),
                ))
                .id();
            if x == 0.0 {
                inside = entity;
            } else {
                outside = entity;
            }
        }
        world
            .run_system_once(bevy::camera::visibility::check_visibility_cpu_culling)
            .unwrap();
        assert_eq!(
            world
                .get::<VisibleEntities>(stage)
                .unwrap()
                .get(std::any::TypeId::of::<Mesh3d>()),
            &[inside]
        );
        world.run_system_once(update_output_expected_instances).unwrap();
        assert_eq!(
            world.get::<CachedCamera>(stage).unwrap().generation(),
            generation + 1,
            "an offscreen but hierarchy-visible mesh must not perpetually invalidate the stage"
        );
        world.run_system_once(update_output_expected_instances).unwrap();
        assert_eq!(
            world.get::<CachedCamera>(stage).unwrap().generation(),
            generation + 1,
            "an unchanged culling result must not invalidate the cache again"
        );
        world
            .entity_mut(inside)
            .insert(GlobalTransform::from_translation(Vec3::new(10.0, 0.0, 0.5)));
        world.entity_mut(outside).insert(GlobalTransform::from(Transform {
            translation: Vec3::new(0.0, 0.0, 0.5),
            rotation: Quat::from_rotation_z(0.4),
            scale: Vec3::new(2.0, 0.5, 1.0),
        }));
        world
            .run_system_once(bevy::camera::visibility::check_visibility_cpu_culling)
            .unwrap();
        assert_eq!(
            world
                .get::<VisibleEntities>(stage)
                .unwrap()
                .get(std::any::TypeId::of::<Mesh3d>()),
            &[outside],
            "static local bounds must keep culling live after translation, rotation and scale"
        );
        world.get_mut::<Camera>(stage).unwrap().is_active = false;
        world.entity_mut(stage).insert(VisibleEntities::default());
        world.run_system_once(update_output_expected_instances).unwrap();
        assert_eq!(
            world.get::<CachedCamera>(stage).unwrap().generation(),
            generation + 1,
            "an inactive view must keep its completed expectation"
        );
    }

    #[test]
    fn output_cache_settles_limits_scene_passes_and_resumes_after_resize_and_hide() {
        let mut world = scene_world();
        world.resource_mut::<Effects>().dynamic = false;
        let owner = world.spawn_empty().id();
        let input = SceneInput {
            geometry: Geometry {
                target_size: UVec2::new(800, 600),
                viewport: URect::from_corners(UVec2::ZERO, UVec2::new(800, 600)),
                ..default()
            },
            reflection_size: UVec2::new(128, 64),
            ..default()
        };
        mount(
            &mut world,
            owner,
            input,
            SceneAssets {
                normal: Handle::default(),
            },
        );
        let stage = world
            .query_filtered::<Entity, With<StageCamera>>()
            .single(&world)
            .unwrap();
        let image = world.resource::<SceneOutput>().image.clone();
        let mut schedule = Schedule::default();
        schedule.add_systems((animate, fit_target, update_output_cameras, publish_activity).chain());
        world.resource_mut::<Time<Real>>().advance_by(Duration::from_secs(2));
        for _ in 0..12 {
            schedule.run(&mut world);
            complete_active_passes(&mut world);
        }
        schedule.run(&mut world);
        assert!(
            !world.get::<Camera>(stage).unwrap().is_active,
            "settled output must be reused on UI frames"
        );

        *world.resource_mut::<Effects>() = Effects {
            dynamic: true,
            adaptive: false,
            manual_fps: 15.0,
            render_scale: 0.5,
        };
        let mut draws = 0;
        let mut idle_frames = 0;
        for _ in 0..120 {
            world
                .resource_mut::<Time<Real>>()
                .advance_by(std::time::Duration::from_secs_f64(1.0 / 120.0));
            schedule.run(&mut world);
            draws += usize::from(world.get::<Camera>(stage).unwrap().is_active);
            idle_frames += usize::from(!world.resource::<SceneActivity>().needs_redraw);
            complete_active_passes(&mut world);
        }
        assert!(
            (14..=18).contains(&draws),
            "15Hz effects should not redraw the stage on 120 UI frames: {draws}"
        );
        assert!(
            idle_frames > 60,
            "manual effects must leave idle opportunities between captures: {idle_frames}"
        );

        world.resource_mut::<Effects>().manual_fps = 1.0;
        let clock = world.resource::<Layers>().presentation.visual.clock;
        let mut draws = 0;
        let mut idle_frames = 0;
        for _ in 0..120 {
            world
                .resource_mut::<Time<Real>>()
                .advance_by(Duration::from_secs_f64(1.0 / 120.0));
            schedule.run(&mut world);
            draws += usize::from(world.get::<Camera>(stage).unwrap().is_active);
            idle_frames += usize::from(!world.resource::<SceneActivity>().needs_redraw);
            complete_active_passes(&mut world);
        }
        assert!(
            (1..=3).contains(&draws),
            "1Hz effects should reuse their output: {draws}"
        );
        assert!(idle_frames > 110, "a 1Hz budget must not demand continuous UI frames");
        assert!(world.resource::<Layers>().presentation.visual.clock > clock + 0.4);
        assert_eq!(
            world.resource::<SceneActivity>().frame_interval,
            Some(Duration::from_secs(1))
        );

        // A low motion budget must not delay layout or theme contrast by a second.
        let prior_frame = world.resource::<Layers>().frame;
        {
            let mut input = world.resource_mut::<SceneInput>();
            input.geometry.cover.min.x += 40.0;
            input.geometry.cover.max.x += 40.0;
            input.palette.dark = 0.0;
        }
        world.resource_mut::<Time<Real>>().advance_by(Duration::ZERO);
        schedule.run(&mut world);
        let next_frame = world.resource::<Layers>().frame;
        assert_eq!(next_frame.scene.x, prior_frame.scene.x, "motion phase stays sampled");
        assert!((next_frame.cover.x - prior_frame.cover.x - 0.05).abs() < 0.0001);
        assert_eq!(next_frame.scene.y, 0.0, "theme contrast applies immediately");
        assert_eq!(world.resource::<Layers>().field_frame.unwrap().scene.y, 0.0);

        world.resource_mut::<SceneInput>().visible = false;
        schedule.run(&mut world);
        assert!(!world.get::<Camera>(stage).unwrap().is_active);
        assert_eq!(world.resource::<SceneOutput>().image, image);
        let passes = world.get::<CachedCamera>(stage).unwrap().passes();
        world.resource_mut::<Effects>().render_scale = 0.1;
        world.resource_mut::<SceneInput>().visible = true;
        for _ in 0..8 {
            schedule.run(&mut world);
            complete_active_passes(&mut world);
        }
        assert!(
            world.get::<CachedCamera>(stage).unwrap().passes() > passes,
            "resuming and changing resolution must produce fresh output"
        );
        assert_eq!(world.resource::<Layers>().environment_size, UVec2::new(80, 60));
    }

    #[test]
    fn manual_deadline_keeps_phase_while_capture_completion_owns_the_wake() {
        #[derive(Resource)]
        struct SceneTime(Instant);

        // Leave the host's Bevy Time unchanged, as can happen at the first update
        // after sleeping on a render timestamp. Keep actual captures pending.
        let mut world = scene_world();
        world.insert_resource(Effects {
            dynamic: true,
            adaptive: false,
            manual_fps: 15.0,
            render_scale: 0.5,
        });
        world.insert_resource(capture::CaptureWake(std::task::Waker::noop().clone()));
        let owner = world.spawn_empty().id();
        mount(
            &mut world,
            owner,
            SceneInput {
                geometry: Geometry {
                    target_size: UVec2::new(800, 600),
                    viewport: URect::from_corners(UVec2::ZERO, UVec2::new(800, 600)),
                    ..default()
                },
                ..default()
            },
            SceneAssets {
                normal: Handle::default(),
            },
        );
        world.run_system_cached(fit_target).unwrap();
        let start = Instant::now();
        world.insert_resource(SceneTime(start));
        let mut schedule = Schedule::default();
        let animate = |world: &mut World, mut queries: Local<AnimateQueries>| {
            let at = world.resource::<SceneTime>().0;
            animate_at(world, &mut queries, || at);
        };
        schedule.add_systems((animate, update_output_cameras, publish_activity).chain());
        schedule.run(&mut world);
        // Let the real text/appearance transition settle before inspecting
        // capture waiting; transition animation must retain continuous frames.
        world.resource_mut::<SceneTime>().0 = start + Duration::from_millis(1030);
        schedule.run(&mut world);
        let deadline = world.resource::<SceneActivity>().next_sample_at.unwrap();
        assert!(deadline > start + Duration::from_millis(1050));
        assert!(deadline < start + Duration::from_millis(1097));
        assert_eq!(
            world.resource::<SceneActivity>().frame_interval,
            None,
            "an exact sampling deadline must not also request periodic polling"
        );
        world.resource_mut::<SceneTime>().0 = start + Duration::from_millis(1050);
        schedule.run(&mut world);
        assert_eq!(world.resource::<SceneActivity>().next_sample_at, Some(deadline));
        assert!(world.query::<&CachedCamera>().iter(&world).any(CachedCamera::pending));
        assert!(
            !world.resource::<SceneActivity>().needs_redraw,
            "pending capture waits for its producer instead of spinning main updates"
        );
        world.resource_mut::<SceneInput>().visible = false;
        schedule.run(&mut world);
        assert_eq!(world.resource::<SceneActivity>().next_sample_at, None);
        assert!(!world.resource::<SceneActivity>().needs_redraw);

        let clock = world.resource::<Layers>().presentation.visual.clock;
        world.resource_mut::<SceneTime>().0 = start + Duration::from_secs(60);
        world.resource_mut::<SceneInput>().visible = true;
        schedule.run(&mut world);
        assert_eq!(world.resource::<Layers>().presentation.visual.clock, clock);
        assert!(world.resource::<SceneActivity>().next_sample_at.unwrap() > start + Duration::from_secs(60));
    }

    fn scene_world() -> World {
        let mut world = World::new();
        init_scene_resources(&mut world);
        world
    }

    fn init_scene_resources(world: &mut World) {
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<CoverMaterial>>();
        world.init_resource::<Assets<Solid>>();
        world.init_resource::<Assets<ContactShadow>>();
        world.init_resource::<Assets<Environment>>();
        world.init_resource::<Assets<ColorField>>();
        world.init_resource::<Assets<Surface>>();
        world.init_resource::<Assets<Reflection>>();
        world.init_resource::<Assets<Composite>>();
        world.init_resource::<Appearance>();
        world.init_resource::<Effects>();
        world.init_resource::<Time>();
        world.init_resource::<Time<Real>>();
        world.init_resource::<SceneActivity>();
    }

    // T2: real mounting/animation and native visibility propagation, no window/GPU.
    #[test]
    fn foreground_camera_requires_visible_host_content() {
        bevy::tasks::ComputeTaskPool::get_or_init(bevy::tasks::TaskPool::new);
        use bevy::camera::visibility::{VisibilityPlugin, VisibilitySystems};
        let mut app = App::new();
        app.add_plugins(VisibilityPlugin).configure_sets(
            PostUpdate,
            (
                VisibilitySystems::CalculateBounds,
                VisibilitySystems::CheckVisibility,
                VisibilitySystems::MarkNewlyHiddenEntitiesInvisible,
            )
                .run_if(|| false),
        );
        let mut world = std::mem::take(app.world_mut());
        init_scene_resources(&mut world);
        let owner = world.spawn_empty().id();
        let cover = world.resource_mut::<Assets<Image>>().add(Image::default());
        mount(
            &mut world,
            owner,
            SceneInput {
                cover: Some(cover),
                ..default()
            },
            SceneAssets {
                normal: Handle::default(),
            },
        );
        world.run_system_cached(fit_target).unwrap();
        world.run_system_once(animate).unwrap();
        let front = world
            .query_filtered::<Entity, With<FrontCamera>>()
            .single(&world)
            .unwrap();
        assert!(
            !world.get::<Camera>(front).unwrap().is_active,
            "empty foreground must not render a pass"
        );
        world.resource_mut::<SceneInput>().foreground_text.push(TextRun {
            text: "Foreground".into(),
            position: Vec2::ZERO,
            font: TextFont::default(),
            color: Color::WHITE,
            line_height: 20.0,
            letter_spacing: 0.0,
            max_width: 200.0,
            max_lines: None,
        });
        world.run_system_once(animate).unwrap();
        assert!(
            world.get::<Camera>(front).unwrap().is_active,
            "workbench foreground still needs its pass"
        );
        world.run_schedule(PostUpdate);
        let visible_meshes = world
            .query_filtered::<(Entity, &InheritedVisibility), (With<SceneOwned>, With<Mesh3d>)>()
            .iter(&world)
            .filter_map(|(entity, visible)| visible.get().then_some(entity))
            .collect::<Vec<_>>();
        assert!(
            !visible_meshes.is_empty(),
            "visible scene must expose its enabled meshes"
        );
        let output = world.resource::<SceneOutput>().image.clone();
        world.resource_mut::<SceneInput>().visible = false;
        world.run_system_once(animate).unwrap();
        world.run_schedule(PostUpdate);
        assert!(
            world
                .query_filtered::<&Camera, With<SceneOwned>>()
                .iter(&world)
                .all(|camera| !camera.is_active)
        );
        let root = world.resource::<Mount>().root;
        assert_eq!(world.get::<Visibility>(root), Some(&Visibility::Hidden));
        assert!(
            world
                .query_filtered::<&InheritedVisibility, (With<SceneOwned>, With<Mesh3d>)>()
                .iter(&world)
                .all(|visibility| !visibility.get()),
            "hidden scene must hide its meshes as well as stop its cameras"
        );
        assert_eq!(
            world.resource::<SceneOutput>().image,
            output,
            "hidden scene retains its cached output"
        );
        world.resource_mut::<SceneInput>().visible = true;
        world.run_system_once(animate).unwrap();
        world.run_schedule(PostUpdate);
        assert!(world.get::<Camera>(front).unwrap().is_active);
        assert!(
            visible_meshes
                .iter()
                .all(|entity| world.get::<InheritedVisibility>(*entity).unwrap().get())
        );
    }
}
