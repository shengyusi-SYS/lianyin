//! Small scene-layer caches. Mesh completion follows successful draw commands,
//! so pending GPU preprocessing/assets cannot freeze an empty texture into the cache.
use bevy::{
    core_pipeline::{
        blit::{BlitPipeline, BlitPipelineKey},
        core_2d::Transparent2d,
        core_3d::{Opaque3d, Transparent3d},
    },
    ecs::{query::ROQueryItem, system::SystemParamItem},
    pbr::DrawMaterial,
    prelude::*,
    render::{
        Render, RenderApp, RenderStartup, RenderSystems,
        extract_component::{ExtractComponent, ExtractComponentPlugin},
        render_phase::{
            AddRenderCommand, DrawFunctions, PhaseItem, RenderCommand, RenderCommandResult, RenderCommandState,
            TrackedRenderPass, ViewSortedRenderPhases,
        },
        render_resource::{PipelineCache, SpecializedRenderPipelines},
        view::{ExtractedView, ResolvedCompositingSpace, ViewTarget},
    },
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::task::Waker;

#[derive(Resource, Clone)]
pub(super) struct CaptureWake(pub(super) Waker);

/// Install the host's update wake in both worlds. Captures remain independent
/// of the host runtime, window backend and UI component library.
/// The scene samples its own clock for manual deadlines. The host schedules
/// SceneActivity::next_sample_at in place of the fallback interval.
/// Wakes advance dependencies or request retries.
pub fn set_update_waker(app: &mut App, wake: Waker) {
    let wake = CaptureWake(wake);
    app.insert_resource(wake.clone());
    app.sub_app_mut(RenderApp).insert_resource(wake);
}

#[derive(Default)]
pub(super) struct Completion {
    generation: AtomicU64,
    passes: AtomicU64,
    drawn_instances: AtomicU64,
    attempted_submission: AtomicU64,
}
impl Completion {
    pub fn passes(&self) -> u64 {
        self.passes.load(Ordering::Acquire)
    }
}
#[derive(Clone, Copy)]
pub(super) enum Layer {
    Text,
    Sea,
    Stage,
}
#[derive(Component, Clone, ExtractComponent)]
#[extract_app(RenderApp)]
pub(super) struct CachedCamera {
    layer: Layer,
    size: UVec2,
    target: AssetId<Image>,
    generation: u64,
    submitted: u64,
    submission: u64,
    empty: bool,
    expected_instances: u64,
    completion: Arc<Completion>,
}
impl CachedCamera {
    pub fn new(layer: Layer, size: UVec2, target: AssetId<Image>) -> Self {
        Self {
            layer,
            size,
            target,
            generation: 1,
            submitted: 0,
            submission: 0,
            empty: false,
            expected_instances: 0,
            completion: Arc::default(),
        }
    }
    pub fn retarget(&mut self, size: UVec2, target: AssetId<Image>) {
        if self.size == size && self.target == target {
            return;
        }
        self.size = size;
        self.target = target;
        self.invalidate();
    }
    pub fn set_empty(&mut self, empty: bool) {
        self.empty = empty;
    }
    pub fn expect_instances(&mut self, count: u64) {
        if self.expected_instances != count {
            self.expected_instances = count;
            self.invalidate();
        }
    }
    pub fn invalidate(&mut self) {
        self.generation += 1;
    }
    pub fn pending(&self) -> bool {
        self.completion.generation.load(Ordering::Acquire) != self.generation
    }
    pub fn needs_pass(&mut self) -> bool {
        // A newer generation may pipeline immediately (adaptive). The same
        // generation waits for its actual render attempt before retrying.
        let render = self.pending()
            && (self.submitted != self.generation
                || self.completion.attempted_submission.load(Ordering::Acquire) >= self.submission);
        if render {
            self.submitted = self.generation;
            self.submission += 1;
        }
        render
    }
    fn finish_attempt(&self) -> bool {
        self.completion
            .attempted_submission
            .fetch_max(self.submission, Ordering::AcqRel)
            < self.submission
    }
    pub fn passes(&self) -> u64 {
        self.completion.passes()
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn record_pass(&self) {
        self.completion.passes.fetch_add(1, Ordering::Release);
        self.completion.generation.store(self.generation, Ordering::Release);
    }
}
pub(super) fn install(app: &mut App) {
    app.add_plugins(ExtractComponentPlugin::<CachedCamera>::default());
    app.add_systems(Update, refresh_targets.before(super::scene::animate));
    app.sub_app_mut(RenderApp)
        .add_render_command::<Transparent3d, (DrawMaterial, RecordDraw)>()
        .add_systems(RenderStartup, observe_opaque_draws)
        .add_systems(
            Render,
            observe_mesh_draws
                .after(RenderSystems::Prepare)
                .before(RenderSystems::Render),
        )
        .add_systems(
            Render,
            (acknowledge, wake_finished_attempts)
                .chain()
                .after(RenderSystems::Render),
        );
}

fn wake_finished_attempts(cameras: Query<&CachedCamera>, wake: Option<Res<CaptureWake>>) {
    let mut finished = false;
    for camera in &cameras {
        let attempted = camera.finish_attempt();
        // The final stage is consumed by the UI later in the same ordered
        // render frame. Its successful pass has no next main-world stage;
        // failed attempts still wake for retry, like every source layer.
        finished |= attempted && (!matches!(camera.layer, Layer::Stage) || camera.pending());
    }
    if finished && let Some(wake) = wake {
        // A skipped draw/target also finishes an attempt. Its owner must retry
        // when resources are ready; successful completion is still checked by
        // acknowledge(), never inferred from this wake.
        wake.0.wake_by_ref();
    }
}

// The tuple runs RecordDraw only if every standard material command succeeds.
// In particular, DrawMesh can skip even with a ready raster pipeline while its
// GPU preprocessing pipelines or mesh buffers are still being prepared.
struct RecordDraw;
impl<P: PhaseItem> RenderCommand<P> for RecordDraw {
    type Param = ();
    type ViewQuery = Option<&'static CachedCamera>;
    type ItemQuery = ();

    fn render<'w>(
        item: &P,
        camera: ROQueryItem<Self::ViewQuery>,
        _entity: Option<()>,
        _param: SystemParamItem<'w, '_, Self::Param>,
        _pass: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        if let Some(camera) = camera {
            camera
                .completion
                .drawn_instances
                .fetch_add(item.batch_range().len() as u64, Ordering::Release);
        }
        RenderCommandResult::Success
    }
}

// Keep the existing opaque draw-function ID: material properties and retained
// bins already refer to it. The original command tuple still performs the draw;
// the final command only records success for cameras with a scene cache.
fn observe_opaque_draws(world: &mut World) {
    let observed = RenderCommandState::<Opaque3d, (DrawMaterial, RecordDraw)>::new(world);
    let mut functions = world.resource::<DrawFunctions<Opaque3d>>().write();
    let standard = functions.id::<DrawMaterial>();
    functions.draw_functions[standard.0 as usize] = Box::new(observed);
}

fn observe_mesh_draws(
    views: Query<(&CachedCamera, &ExtractedView)>,
    functions: Res<DrawFunctions<Transparent3d>>,
    mut phases: ResMut<ViewSortedRenderPhases<Transparent3d>>,
) {
    let functions = functions.read();
    let standard = functions.id::<DrawMaterial>();
    let observed = functions.id::<(DrawMaterial, RecordDraw)>();
    for (camera, view) in &views {
        if !matches!(camera.layer, Layer::Sea | Layer::Stage) {
            continue;
        }
        if let Some(phase) = phases.0.get_mut(&view.retained_view_entity) {
            for item in phase.items.values_mut() {
                if item.draw_function == standard {
                    item.draw_function = observed;
                }
            }
        }
    }
}
fn refresh_targets(mut events: MessageReader<AssetEvent<Image>>, mut cameras: Query<&mut CachedCamera>) {
    for event in events.read() {
        if let AssetEvent::Added { id } | AssetEvent::Modified { id } = event {
            for mut camera in &mut cameras {
                if camera.target == *id {
                    camera.invalidate();
                }
            }
        }
    }
}
fn acknowledge(
    views: Query<(
        &CachedCamera,
        &ExtractedView,
        &ViewTarget,
        Option<&ResolvedCompositingSpace>,
    )>,
    cache: Res<PipelineCache>,
    blit: Res<BlitPipeline>,
    mut blit_pipelines: ResMut<SpecializedRenderPipelines<BlitPipeline>>,
    text: Res<ViewSortedRenderPhases<Transparent2d>>,
    sea: Res<ViewSortedRenderPhases<Transparent3d>>,
) {
    for (camera, view, target, space) in &views {
        let drawn = camera.completion.drawn_instances.swap(0, Ordering::AcqRel);
        // Camera metadata is updated before UI layout resizes the targets. A
        // ready pipeline may therefore have drawn into the previous viewport.
        // Only acknowledge a pass matching the requested target dimensions.
        if UVec2::new(view.viewport.z, view.viewport.w) != camera.size {
            continue;
        }
        let Some(target_format) = target.out_texture_view_format() else {
            continue;
        };
        // Cached cameras each own one output image and use replace compositing.
        // A material draw only updates the intermediate view texture: the final
        // blit can independently be waiting for its shader on the first frame.
        let output_pipeline = blit_pipelines.specialize(
            &cache,
            &blit,
            BlitPipelineKey {
                target_format,
                blend_state: None,
                samples: 1,
                source_space: ResolvedCompositingSpace::space(space),
            },
        );
        if cache.get_render_pipeline(output_pipeline).is_none() {
            continue;
        }
        let ready = match camera.layer {
            Layer::Text => text.0.get(&view.retained_view_entity).is_some_and(|p| {
                (camera.empty || !p.items.is_empty())
                    && p.items
                        .values()
                        .all(|i| cache.get_render_pipeline(i.pipeline).is_some())
            }),
            Layer::Sea => sea.0.get(&view.retained_view_entity).is_some_and(|p| {
                !p.items.is_empty()
                    && drawn == p.items.values().map(|i| i.batch_range().len() as u64).sum::<u64>()
                    && drawn > 0
            }),
            Layer::Stage => drawn == camera.expected_instances,
        };
        if ready {
            camera.record_pass();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::Wake;

    #[test]
    fn captures_wait_for_attempts_retry_skips_and_pipeline_new_generations() {
        // T1: the real shared completion state, without GPU timing substitutes.
        let mut camera = CachedCamera::new(Layer::Sea, UVec2::ONE, Handle::default().id());
        assert!(camera.needs_pass());
        let old = camera.clone();
        assert!(!camera.needs_pass(), "an in-flight generation is not resubmitted");
        camera.invalidate();
        assert!(camera.needs_pass(), "a newer adaptive sample may pipeline");
        let current = camera.clone();
        assert!(old.finish_attempt());
        assert!(!old.finish_attempt(), "the same attempt is acknowledged once");
        old.record_pass();
        assert!(camera.pending(), "an old draw cannot settle a newer generation");
        assert!(
            !camera.needs_pass(),
            "old completion cannot retry the newer in-flight attempt"
        );
        assert!(current.finish_attempt());
        assert!(camera.pending(), "a finished attempt does not prove a successful draw");
        assert!(
            camera.needs_pass(),
            "a skipped draw can retry after the attempt finishes"
        );
        let retry = camera.clone();
        retry.record_pass();
        assert!(retry.finish_attempt());
        assert!(!camera.pending());
        assert!(!camera.needs_pass());
    }

    #[test]
    fn skipped_view_wakes_once_per_attempt_and_stops_after_retirement() {
        // T1: exercise the render-side producer even when no ExtractedView or
        // target exists yet. No thread, renderer, window or wall-clock waits.
        #[derive(Default)]
        struct Count(AtomicU64);
        impl Wake for Count {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let count = Arc::new(Count::default());
        let mut world = World::new();
        world.insert_resource(CaptureWake(Waker::from(count.clone())));
        let mut camera = CachedCamera::new(Layer::Sea, UVec2::ONE, Handle::default().id());
        assert!(camera.needs_pass());
        let entity = world.spawn(camera).id();
        world.run_system_cached(wake_finished_attempts).unwrap();
        assert_eq!(count.0.load(Ordering::Relaxed), 1);
        assert!(world.get::<CachedCamera>(entity).unwrap().pending());
        world.run_system_cached(wake_finished_attempts).unwrap();
        assert_eq!(count.0.load(Ordering::Relaxed), 1);
        assert!(world.get_mut::<CachedCamera>(entity).unwrap().needs_pass());
        world.run_system_cached(wake_finished_attempts).unwrap();
        assert_eq!(count.0.load(Ordering::Relaxed), 2);
        world.despawn(entity);
        world.run_system_cached(wake_finished_attempts).unwrap();
        assert_eq!(count.0.load(Ordering::Relaxed), 2);

        let mut stage = CachedCamera::new(Layer::Stage, UVec2::ONE, Handle::default().id());
        assert!(stage.needs_pass());
        let stage = world.spawn(stage).id();
        world.run_system_cached(wake_finished_attempts).unwrap();
        assert_eq!(count.0.load(Ordering::Relaxed), 3, "a failed final stage still retries");
        assert!(world.get_mut::<CachedCamera>(stage).unwrap().needs_pass());
        world.get::<CachedCamera>(stage).unwrap().record_pass();
        world.run_system_cached(wake_finished_attempts).unwrap();
        assert_eq!(
            count.0.load(Ordering::Relaxed),
            3,
            "final success needs no extra main update"
        );
    }
}
