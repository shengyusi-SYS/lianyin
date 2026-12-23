//! Opt-in numeric attribution for the short scroll journey. No media payloads.
//! Timed envelopes follow Bevy sets; they are not individual-system self time.
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Instant,
};

use crate::ui::widget::cover_images::CoverImages;
use bevy::{
    app::MainScheduleOrder,
    asset::AssetId,
    camera::visibility::{InheritedVisibility, NoCpuCulling, ViewVisibility},
    diagnostic::FrameCount,
    ecs::schedule::{ScheduleLabel, SingleThreadedExecutor},
    prelude::*,
    reflect::{PartialReflect, ReflectRef},
    render::{
        Render, RenderApp, RenderSystems, render_phase::ViewSortedRenderPhases, render_resource::TextureUsages,
        renderer::render_system,
    },
    text::{ComputedTextBlock, FontAtlasSet, FontHinting, RemSize, TextLayoutInfo},
    ui::{
        CalculatedClip, ContentSize, UiSystems, UiTreeDirty,
        layout_tree::{ComputedLayout, TaffyStyle},
        mark_dirty_ui_trees, ui_layout_system, update_computed_nodes,
        widget::{measure_text_system, text_system},
    },
};
use bevy_flair::style::components::StyleMarkers;
use bevy_resvg::prelude::UiSvg;
use lianyin_share::structs::emit::Emt;
use serde::Serialize;

static STORE_ATTRIBUTION: AtomicBool = AtomicBool::new(false);
static STORE_ACCEPTED: AtomicU64 = AtomicU64::new(0);
static STORE_UNCHANGED: AtomicU64 = AtomicU64::new(0);
static INGRESS_EVENTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

// Fixed categories only: no event payloads or per-notification allocation.
pub(crate) fn record_ingress_event(event: &Emt) {
    if !STORE_ATTRIBUTION.load(Ordering::Relaxed) {
        return;
    }
    let category = match event {
        Emt::ControlAuthorityChanged(_) => 0,
        Emt::ZoneSyncChanged(_) => 1,
        Emt::PlayerStateChanged(_) => 2,
        Emt::ZoneSharedObservationChanged(_) => 3,
        Emt::ZoneListChanged(_) => 4,
        Emt::MusicMetadataUpdated(_) => 5,
        Emt::LyricsAuthEpochChanged(_) => 6,
        _ => 7,
    };
    INGRESS_EVENTS[category].fetch_add(1, Ordering::Relaxed);
}

// Each counter is a process-local diagnostic, not a publication revision.
pub(crate) fn record_store_update(changed: bool) {
    if STORE_ATTRIBUTION.load(Ordering::Relaxed) {
        let counter = if changed { &STORE_ACCEPTED } else { &STORE_UNCHANGED };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default, Serialize)]
struct StoreUpdates {
    accepted: u64,
    unchanged: u64,
}

#[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
struct ProfileBegin;
#[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
struct ProfileEnd;

#[derive(Default, Serialize)]
pub(crate) struct IngressTimes {
    pub total_ms: f64,
    pub scope_body_ms: f64,
    pub changed_ms: f64,
    pub previous_drop_ms: f64,
    pub changed: bool,
}

// The slot outlives the closure, so this includes destruction of closure locals.
pub(crate) struct ScopeWatch<'a> {
    start: Option<Instant>,
    slot: &'a Cell<f64>,
}
impl<'a> ScopeWatch<'a> {
    pub(crate) fn new(active: bool, slot: &'a Cell<f64>) -> Self {
        Self {
            start: active.then(Instant::now),
            slot,
        }
    }
}
impl Drop for ScopeWatch<'_> {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            self.slot.set(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

#[derive(Default, Serialize)]
struct ImageChanges {
    count: usize,
    bytes: usize,
}
impl ImageChanges {
    fn add(&mut self, image: Option<&Image>) {
        self.count += 1;
        self.bytes += image.and_then(|i| i.data.as_ref()).map_or(0, Vec::len);
    }
}
#[derive(Default, Serialize)]
struct TextChanges {
    nodes: usize,
    measure_requested: usize,
    text_changed: usize,
    target_changed: usize,
    node_changed: usize,
    hinting_changed: usize,
    layout_outputs_changed: usize,
}
#[derive(Default, Serialize)]
struct MainSample {
    frame: u32,
    at_ms: f64,
    main_stages_ms: f64,
    layout_start_ms: Option<f64>,
    layout_end_ms: Option<f64>,
    observer_ms: f64,
    measure_envelope_ms: f64,
    text_envelope_ms: f64,
    text: TextChanges,
    ingress: IngressTimes,
    store_updates: StoreUpdates,
    ingress_events: [u64; 8],
    font_atlases: usize,
    glyphs: usize,
    font_modified: ImageChanges,
    font_modified_without_glyph_growth: ImageChanges,
    covers_added: ImageChanges,
    covers_modified: ImageChanges,
    svg_added: ImageChanges,
    svg_modified: ImageChanges,
    targets_changed: ImageChanges,
    other_images_changed: ImageChanges,
}
#[derive(Serialize)]
struct Topology {
    at_ms: f64,
    group: &'static str,
    rows: u32,
    tables: usize,
    nonempty_tables: usize,
    largest_table: u32,
    archetypes: usize,
    compute_threads: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage: Option<serde_json::Value>,
}
#[derive(Default, Serialize)]
struct LayoutSample {
    at_ms: f64,
    layout_envelope_ms: f64,
    nodes: usize,
    hidden_nodes: usize,
    display_none: usize,
    cameras: usize,
    active_cameras: usize,
    mesh3d: usize,
    inherited_visible_mesh3d: usize,
    dirty_tree: usize,
    style_changed: usize,
    content_changed: usize,
    transform_changed: usize,
    scroll_changed: usize,
    children_changed: usize,
    parent_changed: usize,
    node_added: usize,
    target_changed: usize,
    output_layout_dirty: usize,
    output_self_dirty: usize,
    output_subtree_dirty: usize,
    transform_inputs: Vec<serde_json::Value>,
}
#[derive(Resource)]
struct MainProfile {
    begin: Instant,
    end: Instant,
    path: PathBuf,
    done: bool,
    started: Instant,
    measure_start: Option<Instant>,
    text_start: Option<Instant>,
    sample: MainSample,
    samples: Vec<MainSample>,
    topology: Vec<Topology>,
    next_topology: f64,
    previous_glyphs: HashMap<AssetId<Image>, usize>,
    font_keys: Vec<FontKeys>,
    next_font_keys: usize,
    style_snapshots: Vec<serde_json::Value>,
    layout_samples: Vec<LayoutSample>,
    layout_pending: Option<(Instant, LayoutSample)>,
    layout_start: Option<Instant>,
    next_layout_ms: f64,
}
impl MainProfile {
    fn active(&self) -> bool {
        !self.done && Instant::now() >= self.begin
    }
}
#[derive(Default, Serialize)]
struct RenderSample {
    frame: u32,
    at_ms: f64,
    render_stages_ms: f64,
    assets_envelope_ms: f64,
    draw_present_envelope_ms: f64,
    assets_start_ms: Option<f64>,
    assets_end_ms: Option<f64>,
    draw_start_ms: Option<f64>,
    draw_end_ms: Option<f64>,
    ui_batches: usize,
    ui_empty_batches: usize,
    ui_draw_batches: usize,
    ui_empty_draw_batches: usize,
    ui_images: usize,
    ui_indices: usize,
}
#[derive(Resource)]
struct RenderProfile {
    begin: Instant,
    end: Instant,
    path: PathBuf,
    done: bool,
    started: Instant,
    asset_start: Option<Instant>,
    draw_start: Option<Instant>,
    sample: RenderSample,
    samples: Vec<RenderSample>,
}

#[derive(Serialize)]
struct FontKeys {
    at_ms: f64,
    // Allocated IDs and sizes only; no font names, paths or text.
    keys: Vec<(u32, u32, f32, u64, usize, usize)>,
}

pub(super) fn install(app: &mut App, begin: Instant, end: Instant, path: PathBuf) {
    super::clock::save(begin, &path);
    STORE_ACCEPTED.store(0, Ordering::Relaxed);
    STORE_UNCHANGED.store(0, Ordering::Relaxed);
    for counter in &INGRESS_EVENTS {
        counter.store(0, Ordering::Relaxed);
    }
    STORE_ATTRIBUTION.store(true, Ordering::Relaxed);
    let capacity = (end.duration_since(begin).as_secs_f64() * 512.0) as usize;
    let now = Instant::now();
    app.insert_resource(MainProfile {
        begin,
        end,
        path: path.clone(),
        done: false,
        started: now,
        measure_start: None,
        text_start: None,
        sample: MainSample::default(),
        samples: Vec::with_capacity(capacity),
        topology: Vec::new(),
        next_topology: 0.0,
        previous_glyphs: HashMap::new(),
        font_keys: Vec::new(),
        next_font_keys: 0,
        style_snapshots: Vec::new(),
        layout_samples: Vec::new(),
        layout_pending: None,
        layout_start: None,
        next_layout_ms: 0.0,
    })
    .add_systems(ProfileBegin, (begin_main, snapshot_topology).chain())
    .add_systems(ProfileEnd, end_main)
    .add_systems(
        PostUpdate,
        (
            before_measure
                .in_set(UiSystems::Content)
                .after(bevy::text::detect_text_needs_rerender)
                .before(measure_text_system),
            after_measure.in_set(UiSystems::Content).after(measure_text_system),
            before_text.in_set(UiSystems::PostLayout).before(text_system),
            after_text.in_set(UiSystems::PostLayout).after(text_system),
            before_layout
                .in_set(UiSystems::Layout)
                .after(mark_dirty_ui_trees)
                .before(ui_layout_system),
            after_layout
                .in_set(UiSystems::Layout)
                .after(ui_layout_system)
                .before(update_computed_nodes),
        ),
    );
    app.edit_schedule(ProfileBegin, |s| {
        s.set_executor(SingleThreadedExecutor::new());
    });
    app.edit_schedule(ProfileEnd, |s| {
        s.set_executor(SingleThreadedExecutor::new());
    });
    let mut order = app.world_mut().resource_mut::<MainScheduleOrder>();
    order.insert_before(First, ProfileBegin);
    order.insert_after(Last, ProfileEnd);
    app.sub_app_mut(RenderApp)
        .insert_resource(RenderProfile {
            begin,
            end,
            path: path.with_file_name("profile-render.json"),
            done: false,
            started: now,
            asset_start: None,
            draw_start: None,
            sample: RenderSample::default(),
            samples: Vec::with_capacity(capacity),
        })
        .add_systems(
            Render,
            (
                begin_render.before(RenderSystems::ExtractCommands),
                before_assets
                    .before(RenderSystems::PrepareAssets)
                    .after(RenderSystems::ExtractCommands),
                after_assets
                    .after(RenderSystems::PrepareAssets)
                    .before(RenderSystems::PrepareMeshes),
                before_draw.before(render_system).in_set(RenderSystems::Render),
                after_draw.after(render_system).in_set(RenderSystems::Render),
                end_render.after(RenderSystems::PostCleanup),
            ),
        );
    super::handoff::install(app, begin, end, &path);
}

pub(crate) fn active(world: &World) -> bool {
    world.get_resource::<MainProfile>().is_some_and(MainProfile::active)
}
pub(crate) fn record_ingress(world: &mut World, times: IngressTimes) {
    if let Some(mut profile) = world.get_resource_mut::<MainProfile>() {
        profile.sample.ingress = times;
    }
}
fn begin_main(mut p: ResMut<MainProfile>) {
    p.started = Instant::now();
    p.sample = MainSample::default();
}
fn before_measure(
    mut p: ResMut<MainProfile>,
    rem: Res<RemSize>,
    texts: Query<(
        Ref<Text>,
        &ComputedTextBlock,
        Ref<ComputedUiRenderTargetInfo>,
        Ref<ContentSize>,
    )>,
) {
    if !p.active() {
        return;
    }
    let observer = Instant::now();
    for (text, block, target, size) in &texts {
        p.sample.text.nodes += 1;
        p.sample.text.text_changed += usize::from(text.is_changed());
        p.sample.text.target_changed += usize::from(target.is_changed());
        p.sample.text.measure_requested += usize::from(
            text.is_changed() || block.needs_rerender(target.is_changed(), rem.is_changed()) || size.is_added(),
        );
    }
    p.sample.observer_ms += observer.elapsed().as_secs_f64() * 1000.0;
    p.measure_start = Some(Instant::now());
}
fn after_measure(mut p: ResMut<MainProfile>) {
    if let Some(start) = p.measure_start.take() {
        p.sample.measure_envelope_ms = start.elapsed().as_secs_f64() * 1000.0;
    }
}
fn before_text(mut p: ResMut<MainProfile>, texts: Query<(Ref<ComputedNode>, Ref<FontHinting>), With<Text>>) {
    if !p.active() {
        return;
    }
    let observer = Instant::now();
    for (node, hinting) in &texts {
        p.sample.text.node_changed += usize::from(node.is_changed());
        p.sample.text.hinting_changed += usize::from(hinting.is_changed());
    }
    p.sample.observer_ms += observer.elapsed().as_secs_f64() * 1000.0;
    p.text_start = Some(Instant::now());
}
fn after_text(mut p: ResMut<MainProfile>, texts: Query<Ref<TextLayoutInfo>, With<Text>>) {
    if let Some(start) = p.text_start.take() {
        p.sample.text_envelope_ms = start.elapsed().as_secs_f64() * 1000.0;
    }
    if !p.active() {
        return;
    }
    let observer = Instant::now();
    p.sample.text.layout_outputs_changed = texts.iter().filter(|info| info.is_changed()).count();
    p.sample.observer_ms += observer.elapsed().as_secs_f64() * 1000.0;
}
// Sample actual framework inputs and output dirty flags at 10 Hz. These systems
// still run each update so Ref change detection describes that update, not the
// accumulated changes since the previous sample. Only numeric geometry and
// component types are retained, with no text or media payloads. These observers
// are installed only by explicit attribution.
fn before_layout(
    mut p: ResMut<MainProfile>,
    archetypes: &bevy::ecs::archetype::Archetypes,
    cameras: Query<&Camera>,
    meshes: Query<&InheritedVisibility, With<Mesh3d>>,
    nodes: Query<(
        bevy::ecs::entity::EntityLocation,
        Ref<Node>,
        Ref<TaffyStyle>,
        Ref<ContentSize>,
        Ref<UiTransform>,
        Ref<ScrollPosition>,
        Ref<UiTreeDirty>,
        Option<Ref<Children>>,
        Option<Ref<ChildOf>>,
        Ref<ComputedUiRenderTargetInfo>,
        Option<&InheritedVisibility>,
    )>,
) {
    if !p.active() {
        return;
    }
    let now = Instant::now();
    let at_ms = now.duration_since(p.begin).as_secs_f64() * 1000.0;
    if at_ms < p.next_layout_ms {
        p.layout_start = Some(Instant::now());
        return;
    }
    p.next_layout_ms = at_ms + 100.0;
    let mut sample = LayoutSample { at_ms, ..default() };
    for camera in &cameras {
        sample.cameras += 1;
        sample.active_cameras += usize::from(camera.is_active);
    }
    for visibility in &meshes {
        sample.mesh3d += 1;
        sample.inherited_visible_mesh3d += usize::from(visibility.get());
    }
    for (location, node, style, content, transform, scroll, tree, children, parent, target, visibility) in &nodes {
        sample.nodes += 1;
        sample.hidden_nodes += usize::from(visibility.is_some_and(|v| !v.get()));
        sample.display_none += usize::from(node.display == Display::None);
        sample.dirty_tree += usize::from(tree.is_changed());
        sample.style_changed += usize::from(style.is_changed());
        sample.content_changed += usize::from(content.is_changed());
        sample.transform_changed += usize::from(transform.is_changed());
        sample.scroll_changed += usize::from(scroll.is_changed());
        sample.children_changed += usize::from(children.is_some_and(|v| v.is_changed()));
        sample.parent_changed += usize::from(parent.is_some_and(|v| v.is_changed()));
        sample.node_added += usize::from(node.is_added());
        sample.target_changed += usize::from(target.is_changed());
        if transform.is_changed()
            && let Some(archetype) = archetypes.get(location.archetype_id)
        {
            sample.transform_inputs.push(serde_json::json!({
                "components":archetype.iter_components().map(|id| id.index()).collect::<Vec<_>>(),
                "translation":format!("{:?}",transform.translation),
                "scale":transform.scale.to_array(),"rotation":transform.rotation.as_radians(),
            }));
        }
    }
    p.sample.observer_ms += now.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    p.layout_start = Some(start);
    p.layout_pending = Some((start, sample));
}
fn after_layout(mut p: ResMut<MainProfile>, layouts: Query<&ComputedLayout>) {
    let now = Instant::now();
    if let Some(start) = p.layout_start.take() {
        p.sample.layout_start_ms = Some(start.duration_since(p.begin).as_secs_f64() * 1000.0);
        p.sample.layout_end_ms = Some(now.duration_since(p.begin).as_secs_f64() * 1000.0);
    }
    let Some((start, mut sample)) = p.layout_pending.take() else {
        return;
    };
    sample.layout_envelope_ms = start.elapsed().as_secs_f64() * 1000.0;
    let observer = Instant::now();
    for layout in &layouts {
        sample.output_layout_dirty += usize::from(layout.layout_dirty());
        sample.output_self_dirty += usize::from(layout.self_dirty());
        sample.output_subtree_dirty += usize::from(layout.subtree_dirty());
    }
    p.sample.observer_ms += observer.elapsed().as_secs_f64() * 1000.0;
    p.layout_samples.push(sample);
}
fn end_main(
    mut p: ResMut<MainProfile>,
    frame: Res<FrameCount>,
    fonts: Res<FontAtlasSet>,
    images: Res<Assets<Image>>,
    covers: Res<CoverImages>,
    svg: Query<&ImageNode, With<UiSvg>>,
    mut events: MessageReader<AssetEvent<Image>>,
) {
    let now = Instant::now();
    if p.done {
        return;
    }
    if now >= p.end {
        p.done = true;
        STORE_ATTRIBUTION.store(false, Ordering::Relaxed);
        super::scroll::save(
            &p.path,
            &serde_json::json!({"samples":p.samples,"topology":p.topology,"font_keys":p.font_keys,"style_snapshots":p.style_snapshots,"layout_samples":p.layout_samples,
            "ingress_event_categories":["authority","zone_sync","player_state","shared_observation","zone_roster","music_metadata","lyrics_epoch","other"],
            "note":"Diagnostic attribution. Main/Render frame IDs use Bevy FrameCount after Last and its existing render extraction. Set envelopes may include intervening systems; Main excludes its facilitator. Event counts classify ingress, not accepted fact changes. Image byte counts are retained CPU payloads, not measured GPU transfer bytes."}),
            "profile-main",
        );
        return;
    }
    let observer = Instant::now();
    p.sample.main_stages_ms = now.duration_since(p.started).as_secs_f64() * 1000.0;
    p.sample.frame = frame.0;
    p.sample.ingress_events = std::array::from_fn(|i| INGRESS_EVENTS[i].swap(0, Ordering::Relaxed));
    p.sample.store_updates = StoreUpdates {
        accepted: STORE_ACCEPTED.swap(0, Ordering::Relaxed),
        unchanged: STORE_UNCHANGED.swap(0, Ordering::Relaxed),
    };
    let atlas: HashMap<_, _> = fonts
        .values()
        .flatten()
        .map(|a| (a.texture.id(), a.glyph_to_atlas_index.len()))
        .collect();
    let cover_ids: HashSet<_> = covers.resident_image_ids().collect();
    let svg_ids: HashSet<_> = svg.iter().map(|node| node.image.id()).collect();
    let mut seen = HashSet::new();
    for event in events.read() {
        let (id, modified) = match event {
            AssetEvent::Added { id } => (*id, false),
            AssetEvent::Modified { id } => (*id, true),
            _ => continue,
        };
        if !seen.insert((id, modified)) {
            continue;
        }
        let image = images.get(id);
        if let Some(glyphs) = atlas.get(&id) {
            if modified {
                p.sample.font_modified.add(image);
                if p.previous_glyphs.get(&id) == Some(glyphs) {
                    p.sample.font_modified_without_glyph_growth.add(image);
                }
            }
        } else if cover_ids.contains(&id) {
            if modified {
                p.sample.covers_modified.add(image);
            } else {
                p.sample.covers_added.add(image);
            }
        } else if svg_ids.contains(&id) {
            if modified {
                p.sample.svg_modified.add(image);
            } else {
                p.sample.svg_added.add(image);
            }
        } else if image.is_some_and(|i| i.texture_descriptor.usage.contains(TextureUsages::RENDER_ATTACHMENT)) {
            p.sample.targets_changed.add(image);
        } else {
            p.sample.other_images_changed.add(image);
        }
    }
    p.sample.font_atlases = atlas.len();
    p.sample.glyphs = atlas.values().sum();
    let at_ms = now.saturating_duration_since(p.begin).as_secs_f64() * 1000.0;
    if now >= p.begin
        && [0.0, 6000.0, 20000.0, 26000.0]
            .get(p.next_font_keys)
            .is_some_and(|deadline| at_ms >= *deadline)
    {
        p.font_keys.push(FontKeys {
            at_ms,
            keys: fonts
                .iter()
                .map(|(key, atlases)| {
                    (
                        key.id,
                        key.index,
                        f32::from_bits(key.font_size_bits),
                        key.variations_hash,
                        atlases.len(),
                        atlases.iter().map(|atlas| atlas.glyph_to_atlas_index.len()).sum(),
                    )
                })
                .collect(),
        });
        p.next_font_keys += 1;
    }
    p.previous_glyphs = atlas;
    p.sample.observer_ms += observer.elapsed().as_secs_f64() * 1000.0;
    if now >= p.begin {
        p.sample.at_ms = now.duration_since(p.begin).as_secs_f64() * 1000.0;
        let sample = std::mem::take(&mut p.sample);
        p.samples.push(sample);
    }
}

fn snapshot_topology(world: &mut World) {
    let Some(p) = world.get_resource::<MainProfile>() else {
        return;
    };
    let now = Instant::now();
    if now < p.begin || p.done {
        return;
    }
    let at_ms = now.duration_since(p.begin).as_secs_f64() * 1000.0;
    if at_ms < p.next_topology {
        return;
    }
    fn capture<F: bevy::ecs::query::QueryFilter>(world: &mut World, group: &'static str, at_ms: f64) -> Topology {
        let query = world.query_filtered::<Entity, F>();
        let counts: Vec<_> = query
            .matched_tables()
            .map(|id| world.storages().tables[id].entity_count())
            .collect();
        // Type names, IDs and counts only. Preserve component combinations for
        // offline attribution instead of guessing from table count alone.
        let storage = (group == "ui_nodes").then(|| {
            let mut components = HashMap::new();
            let archetypes: Vec<_> = query
                .matched_archetypes()
                .filter_map(|id| {
                    let archetype = &world.archetypes()[id];
                    if archetype.is_empty() {
                        return None;
                    }
                    let ids: Vec<_> = archetype
                        .iter_components()
                        .map(|id| {
                            if let Some(info) = world.components().get_info(id) {
                                components.entry(id.index()).or_insert_with(|| {
                                    serde_json::json!({
                                        "name":info.name().to_string(),"bytes":info.layout().size(),
                                        "table":info.storage_type() == bevy::ecs::component::StorageType::Table,
                                    })
                                });
                            }
                            id.index()
                        })
                        .collect();
                    Some(serde_json::json!({"rows":archetype.len(),"components":ids}))
                })
                .collect();
            serde_json::json!({"archetypes":archetypes,"components":components})
        });
        Topology {
            at_ms,
            group,
            rows: counts.iter().sum(),
            tables: counts.len(),
            nonempty_tables: counts.iter().filter(|count| **count > 0).count(),
            largest_table: counts.into_iter().max().unwrap_or(0),
            archetypes: query.matched_archetypes().count(),
            compute_threads: bevy::tasks::ComputeTaskPool::get().thread_num(),
            storage,
        }
    }
    let nodes = capture::<With<Node>>(world, "ui_nodes", at_ms);
    let visibility = capture::<(With<ViewVisibility>, Without<NoCpuCulling>)>(world, "view_visibility", at_ms);
    let mut styles = world.query::<&StyleMarkers>();
    let mut states = HashMap::<String, usize>::new();
    for marker in styles.iter(world) {
        // Reflection is used only for this numeric diagnostic of the locked
        // dependency's private phase; production does not inspect its fields.
        let ReflectRef::Struct(marker) = marker.reflect_ref() else {
            continue;
        };
        let Some(phase) = marker.field("current_system") else {
            continue;
        };
        let ReflectRef::Enum(phase) = phase.reflect_ref() else {
            continue;
        };
        let name = phase.variant_name();
        *states.entry(name.to_owned()).or_default() += 1;
    }
    let effects = world.get_resource::<lianyin_player_scene::Effects>().map(|e| {
        serde_json::json!({
        "dynamic":e.dynamic,"adaptive":e.adaptive,"fps":e.manual_fps,"scale":e.render_scale})
    });
    let captures = lianyin_player_scene::inspect(world).map(|scene| {
        scene
            .captures
            .into_iter()
            .map(|capture| {
                serde_json::json!({
                    "layer":capture.layer,"active":capture.active,"generation":capture.generation,
                    "passes":capture.passes,"pending":capture.pending,
                })
            })
            .collect::<Vec<_>>()
    });
    // Two journey snapshots only: keep the actual clipping depth observable
    // before deciding whether repeated ancestor regions warrant another change.
    let mut clipped_text =
        world.query_filtered::<(&ComputedNode, &InheritedVisibility, Option<&CalculatedClip>), With<Text>>();
    let mut clip_depths = std::collections::BTreeMap::<usize, usize>::new();
    let mut equal_clip_axes = 0;
    let mut fully_clipped_text = 0;
    for (node, visibility, clip) in clipped_text.iter(world) {
        if node.is_empty() || !visibility.get() {
            continue;
        }
        if clip.is_some_and(CalculatedClip::is_fully_clipped) {
            fully_clipped_text += 1;
            continue;
        }
        let rects = clip.and_then(CalculatedClip::rects).unwrap_or_default();
        *clip_depths.entry(rects.len()).or_default() += 1;
        equal_clip_axes += rects
            .windows(2)
            .filter(|pair| pair[0].world_to_clip_local.matrix2 == pair[1].world_to_clip_local.matrix2)
            .count();
    }
    let mut p = world.resource_mut::<MainProfile>();
    p.topology.extend([nodes, visibility]);
    p.style_snapshots.push(
        serde_json::json!({"at_ms":at_ms,"states":states,"effects":effects,"captures":captures,
            "text_clip_depths":clip_depths,"adjacent_equal_clip_axes":equal_clip_axes,
            "fully_clipped_text":fully_clipped_text}),
    );
    p.next_topology = if at_ms < 1000.0 { 20000.0 } else { f64::INFINITY };
}

fn begin_render(mut p: ResMut<RenderProfile>) {
    p.started = Instant::now();
    p.sample = RenderSample::default();
}
fn before_assets(mut p: ResMut<RenderProfile>) {
    let now = Instant::now();
    p.asset_start = Some(now);
    p.sample.assets_start_ms = (now >= p.begin).then(|| now.duration_since(p.begin).as_secs_f64() * 1000.0);
}
fn after_assets(mut p: ResMut<RenderProfile>) {
    let now = Instant::now();
    p.sample.assets_end_ms = (now >= p.begin).then(|| now.duration_since(p.begin).as_secs_f64() * 1000.0);
    if let Some(t) = p.asset_start.take() {
        p.sample.assets_envelope_ms = t.elapsed().as_secs_f64() * 1000.0;
    }
}
fn before_draw(
    mut p: ResMut<RenderProfile>,
    batches: Query<&bevy::ui_render::UiBatch>,
    phases: Res<ViewSortedRenderPhases<bevy::ui_render::TransparentUi>>,
) {
    let mut images = HashSet::new();
    for batch in &batches {
        p.sample.ui_batches += 1;
        p.sample.ui_empty_batches += usize::from(batch.range.is_empty());
        p.sample.ui_indices += (batch.range.end - batch.range.start) as usize;
        images.insert(batch.image);
    }
    p.sample.ui_images = images.len();
    // Follow native render_range's batch stepping. Allocated zero-index
    // batches whose phase range is empty never reach the draw commands.
    for phase in phases.values() {
        let mut index = 0;
        while let Some((_, item)) = phase.items.get_index(index) {
            if item.batch_range.is_empty() {
                index += 1;
                continue;
            }
            if let Ok(batch) = batches.get(item.entity.0) {
                p.sample.ui_draw_batches += 1;
                p.sample.ui_empty_draw_batches += usize::from(batch.range.is_empty());
            }
            index += item.batch_range.len();
        }
    }
    let now = Instant::now();
    p.draw_start = Some(now);
    p.sample.draw_start_ms = (now >= p.begin).then(|| now.duration_since(p.begin).as_secs_f64() * 1000.0);
}
fn after_draw(mut p: ResMut<RenderProfile>) {
    let now = Instant::now();
    p.sample.draw_end_ms = (now >= p.begin).then(|| now.duration_since(p.begin).as_secs_f64() * 1000.0);
    if let Some(t) = p.draw_start.take() {
        p.sample.draw_present_envelope_ms = t.elapsed().as_secs_f64() * 1000.0;
    }
}
fn end_render(mut p: ResMut<RenderProfile>, frame: Res<FrameCount>) {
    let now = Instant::now();
    if p.done || now < p.begin {
        return;
    }
    if now >= p.end {
        p.done = true;
        super::scroll::save(&p.path, &p.samples, "profile-render");
        return;
    }
    p.sample.at_ms = now.duration_since(p.begin).as_secs_f64() * 1000.0;
    p.sample.frame = frame.0;
    p.sample.render_stages_ms = now.duration_since(p.started).as_secs_f64() * 1000.0;
    let sample = std::mem::take(&mut p.sample);
    p.samples.push(sample);
}
