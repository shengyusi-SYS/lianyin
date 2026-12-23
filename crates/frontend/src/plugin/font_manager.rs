//! 系统字体管理插件。
//!
//! - 启动时注入系统字体到 Bevy 0.20 FontCx 字体集合
//! - 自动探测推荐字体并应用 concrete Handle
//! - 支持运行时切换 UI 字体
//!
//! 普通 UI 默认文本最终使用稳定的具体 `Handle<Font>`。`FontSource::system_ui()`
//! 等 generic source 只保留给显式高级场景，避免动态 UI 反复进入
//! parley/fontique 系统字体解析、fallback 与 shape/layout 缓存路径。

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use bevy::asset::Assets;
use bevy::ecs::lifecycle::Insert;
use bevy::image::Image;
use bevy::prelude::*;
use bevy::text::{
    EditableText, Font, FontAtlasSet, FontCx, FontHinting, FontSource, TextFont, load_font_assets_into_font_collection,
};
use bevy::time::common_conditions::on_timer;
use bevy::ui::{UiSystems, prelude::Text};
use lianyin_share::structs::settings::{FontSelection, FrontendSettings};

use crate::frontend_store::FrontendStore;

// ─── 分平台推荐字体优先级列表 ──────────────────────────────────────────────

#[cfg(target_os = "macos")]
const PREFERRED_FONTS: &[&str] = &[
    // Apple 原生 CJK
    "PingFang SC",
    // 跨平台高质量 CJK
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "Source Han Sans SC",
    "Source Han Sans",
    // macOS 备选 CJK
    "Hiragino Sans GB",
    "Hiragino Sans",
    "STHeiti",
    // Latin UI 兜底
    "Helvetica Neue",
];

#[cfg(target_os = "windows")]
const PREFERRED_FONTS: &[&str] = &[
    // Windows 原生 CJK
    "Microsoft YaHei",
    "Microsoft YaHei UI",
    // 跨平台高质量 CJK
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "Source Han Sans SC",
    // Windows 备选 CJK
    "SimHei",
    "DengXian",
    // Latin UI 兜底
    "Segoe UI",
];

#[cfg(target_os = "linux")]
const PREFERRED_FONTS: &[&str] = &[
    // Linux 最常见 CJK
    "Noto Sans CJK SC",
    "Noto Sans SC",
    // 备选开源 CJK
    "Source Han Sans SC",
    "Source Han Sans",
    "WenQuanYi Micro Hei",
    "WenQuanYi Zen Hei",
    // Latin UI 兜底
    "Ubuntu",
    "DejaVu Sans",
];

#[cfg(target_os = "android")]
const PREFERRED_FONTS: &[&str] = &[
    // ROM 定制字体（命中即确定 ROM，体验最贴近原生）
    "MiSans",            // 小米 MIUI / HyperOS
    "HarmonyOS Sans SC", // 华为 EMUI / HarmonyOS
    "HarmonyOS Sans",
    "OPlus Sans", // 一加 / OPPO ColorOS
    "OPPO Sans",
    "vivo Sans", // vivo OriginOS
    // AOSP / Pixel 标准字体
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "Noto Sans CJK",
    // 其他可能的名称
    "Source Han Sans SC",
    "Droid Sans Fallback",
    // Latin 兜底
    "Roboto",
];

// The iOS system font set does not guarantee a readable Simplified Chinese
// face for this renderer. Load the bundled OFL font through the same collection.
#[cfg(target_os = "ios")]
const PREFERRED_FONTS: &[&str] = &["Noto Sans CJK SC"];

// 未覆盖的平台使用通用列表
#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
    target_os = "android",
    target_os = "ios"
)))]
const PREFERRED_FONTS: &[&str] = &[
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "Source Han Sans SC",
    "PingFang SC",
    "Microsoft YaHei",
];

// ─── Android 字体目录 ──────────────────────────────────────────────────────

#[cfg(target_os = "android")]
const ANDROID_FONT_DIRS: &[&str] = &[
    "/system/fonts/",
    "/system/product/fonts/",
    "/system_ext/fonts/",
    "/product/fonts/",
];

// ─── Resources ─────────────────────────────────────────────────────────────

const UI_FONT_ATLAS_BUDGET_BYTES: u64 = 128 * 1024 * 1024;
const UI_FONT_ATLAS_CHECK_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Resource)]
struct UiFontAtlasBudgetBytes(u64);

impl Default for UiFontAtlasBudgetBytes {
    fn default() -> Self {
        Self(UI_FONT_ATLAS_BUDGET_BYTES)
    }
}

/// 当前 FontCx 字体集合中可用于 UI 的系统字体列表。
#[derive(Resource, Clone, Debug, Default)]
pub struct FontRegistry {
    system_families: Vec<String>,
    /// 系统 family 的 concrete asset 身份与显式 owner 目录。
    assets: FontAssetCatalog,
}

impl FontRegistry {
    pub fn system_families(&self) -> &[String] {
        &self.system_families
    }

    fn replace_system_families(&mut self, mut families: Vec<String>) {
        families.sort();
        families.dedup();
        self.system_families = families;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FontAssetOwner {
    Active,
    DialogPreview(u64),
    Refresh(u64),
}

#[derive(Clone, Debug)]
pub struct FontAssetEntry {
    pub handle: Handle<Font>,
    pub owners: HashSet<FontAssetOwner>,
}

#[derive(Clone, Debug, Default)]
pub struct FontAssetCatalog {
    entries: HashMap<String, FontAssetEntry>,
}

impl FontAssetCatalog {
    fn acquire_family_handle(
        &mut self,
        family: &str,
        owner: FontAssetOwner,
        load: impl FnOnce() -> Handle<Font>,
    ) -> Handle<Font> {
        let entry = self.entries.entry(family.to_owned()).or_insert_with(|| FontAssetEntry {
            handle: load(),
            owners: HashSet::new(),
        });
        entry.owners.insert(owner);
        entry.handle.clone()
    }

    fn acquire_family(
        &mut self,
        family: &str,
        owner: FontAssetOwner,
        font_cx: &mut FontCx,
        fonts: &mut Assets<Font>,
    ) -> anyhow::Result<Handle<Font>> {
        if let Some(entry) = self.entries.get_mut(family) {
            entry.owners.insert(owner);
            return Ok(entry.handle.clone());
        }

        let handle = load_uncached_ui_font_asset(font_cx, fonts, family)?;
        Ok(self.acquire_family_handle(family, owner, || handle))
    }

    fn release_owner(&mut self, owner: &FontAssetOwner) {
        for entry in self.entries.values_mut() {
            entry.owners.remove(owner);
        }
    }

    fn release_owner_and_take_unowned(&mut self, owner: &FontAssetOwner) -> Vec<Handle<Font>> {
        let released_families = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.owners.contains(owner))
            .map(|(family, _)| family.clone())
            .collect::<Vec<_>>();
        let mut retired = Vec::new();
        for family in released_families {
            let remove = self.entries.get_mut(&family).is_some_and(|entry| {
                entry.owners.remove(owner);
                entry.owners.is_empty()
            });
            if remove && let Some(entry) = self.entries.remove(&family) {
                retired.push(entry.handle);
            }
        }
        retired
    }

    fn transfer_owner_to_loaded_family(
        &mut self,
        family: &str,
        owner: FontAssetOwner,
        load: impl FnOnce() -> Result<Handle<Font>, String>,
    ) -> Result<(Handle<Font>, Vec<Handle<Font>>), String> {
        let handle = if let Some(entry) = self.entries.get_mut(family) {
            entry.owners.insert(owner.clone());
            entry.handle.clone()
        } else {
            let loaded = load()?;
            self.acquire_family_handle(family, owner.clone(), || loaded)
        };

        let previous_families = self
            .entries
            .iter()
            .filter(|(candidate, entry)| candidate.as_str() != family && entry.owners.contains(&owner))
            .map(|(candidate, _)| candidate.clone())
            .collect::<Vec<_>>();
        let mut retired = Vec::new();
        for previous_family in previous_families {
            let remove = self.entries.get_mut(&previous_family).is_some_and(|entry| {
                entry.owners.remove(&owner);
                entry.owners.is_empty()
            });
            if remove && let Some(entry) = self.entries.remove(&previous_family) {
                retired.push(entry.handle);
            }
        }
        Ok((handle, retired))
    }

    fn entry_mut(&mut self, family: &str) -> Option<&mut FontAssetEntry> {
        self.entries.get_mut(family)
    }
}

/// 当前已应用的 UI 字体。
#[derive(Resource, Clone, Debug, Default)]
pub struct ActiveUiFont {
    pub family: Option<String>,
    pub source: ActiveUiFontSource,
    pub version: u64,
    /// 默认 UI 文本实际使用的具体字体 handle。
    pub handle: Handle<Font>,
    /// 上一轮 active handle，用于字体切换时精确刷新默认 UI 文本。
    previous_handle: Option<Handle<Font>>,
}

#[derive(Component, Clone, Copy, Debug, Default)]
pub struct FontPreviewText;

/// 请求为字体选择弹窗解析单个候选字体。
#[derive(Event, Clone, Debug)]
pub struct ResolveFontDialogPreview {
    pub dialog: Entity,
    pub session_id: u64,
    pub generation: u64,
    pub selection: FontSelection,
}

/// 字体选择弹窗候选字体的解析结果。
#[derive(Event, Clone, Debug)]
pub struct FontDialogPreviewResolved {
    pub dialog: Entity,
    pub session_id: u64,
    pub generation: u64,
    pub selection: FontSelection,
    pub result: Result<ResolvedFontDialogPreview, FontDialogPreviewFailure>,
}

#[derive(Clone, Debug)]
pub struct ResolvedFontDialogPreview {
    pub family: Option<String>,
    pub handle: Handle<Font>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontDialogPreviewFailure {
    UnavailableSystemFamily(String),
    ImportedUnsupported,
    LoadFailed { family: String, message: String },
}

/// 释放一个字体选择弹窗会话持有的候选字体。
#[derive(Event, Clone, Copy, Debug)]
pub struct ReleaseFontDialogPreview {
    pub session_id: u64,
}

#[derive(Clone, Debug)]
struct PendingFontSwitch {
    generation: u64,
    selection: FontSelection,
}

#[derive(Clone, Debug)]
pub struct ActiveFontRefreshLease {
    pub generation: u64,
    pub source_handle: Handle<Font>,
}

#[derive(Resource, Default)]
struct FontTransitionQueue {
    pending: Option<PendingFontSwitch>,
    refresh: Option<ActiveFontRefreshLease>,
    latest_generation: u64,
}

impl FontTransitionQueue {
    fn enqueue_switch(&mut self, selection: FontSelection) {
        let generation = self.latest_generation.saturating_add(1);
        self.enqueue(PendingFontSwitch { generation, selection });
    }

    fn enqueue(&mut self, request: PendingFontSwitch) {
        if request.generation < self.latest_generation {
            return;
        }
        self.latest_generation = request.generation;
        self.pending = Some(request);
    }

    fn take_next(&mut self) -> Option<PendingFontSwitch> {
        if self.refresh.is_some() {
            return None;
        }
        self.pending.take()
    }

    fn begin_refresh(&mut self, lease: ActiveFontRefreshLease) {
        self.refresh = Some(lease);
    }

    fn complete_refresh(&mut self, generation: u64) -> Option<ActiveFontRefreshLease> {
        if self
            .refresh
            .as_ref()
            .is_some_and(|lease| lease.generation == generation)
        {
            self.refresh.take()
        } else {
            None
        }
    }
}

#[derive(Resource)]
struct ActiveFontTransition {
    lease: ActiveFontRefreshLease,
    source_family: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActiveUiFontSource {
    #[default]
    Auto,
    SystemFamily,
    ImportedFallback,
}

// ─── Plugin ────────────────────────────────────────────────────────────────

/// 字体切换事件
#[derive(Event)]
pub struct SwitchFontEvent {
    pub selection: FontSelection,
}

// Bevy rebuilds FontCx when a preview asset is retired. Keep bundled data
// alive so that this rebuild also restores the iOS CJK fallback.
#[cfg(target_os = "ios")]
#[derive(Resource)]
struct IosBundledUiFont {
    _handle: Handle<Font>,
}

pub struct FontManagerPlugin;

#[derive(SystemSet, Clone, Debug, Hash, PartialEq, Eq)]
pub enum FontTransitionSet {
    Collect,
    Flush,
    Drain,
}

impl Plugin for FontManagerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<FontRegistry>()
            .init_resource::<ActiveUiFont>()
            .init_resource::<UiFontAtlasBudgetBytes>()
            .add_systems(Startup, (load_system_fonts, apply_initial_font).chain())
            .add_observer(handle_switch_font)
            .add_observer(resolve_font_dialog_preview)
            .add_observer(release_font_dialog_preview)
            .add_observer(apply_active_ui_font_on_insert);
        app.add_systems(
            PostUpdate,
            maintain_ui_font_atlas_budget
                .run_if(on_timer(UI_FONT_ATLAS_CHECK_INTERVAL))
                .in_set(UiSystems::Prepare),
        );
        configure_font_transition_runtime(app);
        #[cfg(target_os = "ios")]
        app.add_systems(
            PostUpdate,
            maintain_bundled_han_fallback
                .run_if(resource_changed::<Assets<Font>>)
                .after(load_font_assets_into_font_collection)
                .before(UiSystems::Content),
        );
    }
}

fn maintain_ui_font_atlas_budget(
    budget: Res<UiFontAtlasBudgetBytes>,
    images: Res<Assets<Image>>,
    mut font_atlas_set: ResMut<FontAtlasSet>,
    mut ui_text: Query<&mut Text>,
    mut editable_text_hinting: Query<&mut FontHinting, With<EditableText>>,
) {
    if font_atlas_set.total_bytes(&images) <= budget.0 {
        return;
    }

    font_atlas_set.clear();
    for mut text in &mut ui_text {
        text.set_changed();
    }
    for mut hinting in &mut editable_text_hinting {
        hinting.set_changed();
    }
}

fn resolve_font_dialog_preview(
    event: On<ResolveFontDialogPreview>,
    mut font_cx: ResMut<FontCx>,
    mut fonts: ResMut<Assets<Font>>,
    mut registry: ResMut<FontRegistry>,
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
) {
    let request = event.event();
    let resolved_auto_family = resolve_auto_font(
        &mut font_cx,
        &mut fonts,
        &mut registry,
        &i18n.locale(),
        FontAssetOwner::DialogPreview(request.session_id),
    );
    let selected_system_family_available = match &request.selection {
        FontSelection::SystemFamily { family } => font_family_available(&mut font_cx, family),
        FontSelection::Auto | FontSelection::Imported { .. } => false,
    };
    let result = resolve_font_dialog_preview_with_loader(
        &request.selection,
        request.session_id,
        resolved_auto_family,
        selected_system_family_available,
        &mut registry.assets,
        |family| load_uncached_ui_font_asset(&mut font_cx, &mut fonts, family).map_err(|error| error.to_string()),
    )
    .map(|resolution| {
        retire_font_dialog_preview_assets(&mut fonts, resolution.retired);
        resolution.resolved
    });

    commands.trigger(FontDialogPreviewResolved {
        dialog: request.dialog,
        session_id: request.session_id,
        generation: request.generation,
        selection: request.selection.clone(),
        result,
    });
}

fn release_font_dialog_preview(
    event: On<ReleaseFontDialogPreview>,
    mut registry: ResMut<FontRegistry>,
    mut fonts: ResMut<Assets<Font>>,
) {
    let retired = release_font_dialog_preview_owner(&mut registry.assets, event.session_id);
    retire_font_dialog_preview_assets(&mut fonts, retired);
}

#[derive(Debug)]
struct FontDialogPreviewResolution {
    resolved: ResolvedFontDialogPreview,
    retired: Vec<Handle<Font>>,
}

fn resolve_font_dialog_preview_with_loader(
    selection: &FontSelection,
    session_id: u64,
    resolved_auto_family: Option<String>,
    selected_system_family_available: bool,
    catalog: &mut FontAssetCatalog,
    mut load: impl FnMut(&str) -> Result<Handle<Font>, String>,
) -> Result<FontDialogPreviewResolution, FontDialogPreviewFailure> {
    let owner = FontAssetOwner::DialogPreview(session_id);
    let family = match selection {
        FontSelection::Auto => resolved_auto_family,
        FontSelection::SystemFamily { family } => {
            if !selected_system_family_available {
                return Err(FontDialogPreviewFailure::UnavailableSystemFamily(family.clone()));
            }
            Some(family.clone())
        }
        FontSelection::Imported { .. } => return Err(FontDialogPreviewFailure::ImportedUnsupported),
    };

    let Some(family) = family else {
        let retired = catalog.release_owner_and_take_unowned(&owner);
        return Ok(FontDialogPreviewResolution {
            resolved: ResolvedFontDialogPreview {
                family: None,
                handle: Handle::default(),
            },
            retired,
        });
    };

    let (handle, retired) = catalog
        .transfer_owner_to_loaded_family(&family, owner, || load(&family))
        .map_err(|message| FontDialogPreviewFailure::LoadFailed {
            family: family.clone(),
            message,
        })?;
    Ok(FontDialogPreviewResolution {
        resolved: ResolvedFontDialogPreview {
            family: Some(family),
            handle,
        },
        retired,
    })
}

fn release_font_dialog_preview_owner(catalog: &mut FontAssetCatalog, session_id: u64) -> Vec<Handle<Font>> {
    catalog.release_owner_and_take_unowned(&FontAssetOwner::DialogPreview(session_id))
}

fn retire_font_dialog_preview_assets(fonts: &mut Assets<Font>, retired: Vec<Handle<Font>>) {
    for handle in retired {
        fonts.remove(handle.id());
    }
}

fn configure_font_transition_runtime(app: &mut App) {
    app.init_resource::<FontTransitionQueue>()
        .configure_sets(
            Update,
            (
                FontTransitionSet::Collect,
                FontTransitionSet::Flush,
                FontTransitionSet::Drain,
            )
                .chain(),
        )
        .add_systems(Update, ApplyDeferred.in_set(FontTransitionSet::Flush))
        .add_systems(
            Update,
            process_font_transition
                .run_if(font_transition_ready)
                .in_set(FontTransitionSet::Drain),
        )
        .add_systems(
            PostUpdate,
            (refresh_active_ui_font_handles, complete_active_font_transition)
                .chain()
                .run_if(resource_changed::<ActiveUiFont>.or_else(resource_exists::<ActiveFontTransition>))
                .after(load_font_assets_into_font_collection),
        );
}

fn font_transition_ready(queue: Res<FontTransitionQueue>, active: Option<Res<ActiveFontTransition>>) -> bool {
    queue.pending.is_some() && queue.refresh.is_none() && active.is_none()
}

fn process_font_transition(world: &mut World) {
    process_font_transition_with(world, |world, selection| {
        let locale = world.resource::<crate::i18n::I18n>().locale();
        world.resource_scope(|world, mut font_cx: Mut<FontCx>| {
            world.resource_scope(|world, mut fonts: Mut<Assets<Font>>| {
                world.resource_scope(|world, mut registry: Mut<FontRegistry>| {
                    let mut active = world.resource_mut::<ActiveUiFont>();
                    apply_font_selection(selection, &locale, &mut font_cx, &mut fonts, &mut registry, &mut active)
                })
            })
        })
    });
}

fn process_font_transition_with(
    world: &mut World,
    apply: impl FnOnce(&mut World, &FontSelection) -> ResolveFontOutcome,
) {
    if world.contains_resource::<ActiveFontTransition>() {
        return;
    }
    let request = world.resource_scope(|_world, mut queue: Mut<FontTransitionQueue>| queue.take_next());
    let Some(request) = request else {
        return;
    };

    // Global text refresh still reads the pre-transition handle. Capture and pin
    // that source before the selected font mutates Active.
    let refresh_source = font_refresh_source(world.resource::<ActiveUiFont>());
    let outcome = apply(world, &request.selection);

    let ResolveFontOutcome::Applied = &outcome else {
        return;
    };

    let generation = world.resource::<ActiveUiFont>().version;
    let lease = ActiveFontRefreshLease {
        generation,
        source_handle: refresh_source.handle.clone(),
    };
    let lease = if let Some(family) = refresh_source.family.as_deref() {
        begin_font_refresh_lease(
            generation,
            family,
            refresh_source.handle.clone(),
            &mut world.resource_mut::<FontRegistry>().assets,
        )
    } else {
        lease
    };
    world.resource_mut::<FontTransitionQueue>().begin_refresh(lease.clone());
    world.insert_resource(ActiveFontTransition {
        lease,
        source_family: refresh_source.family,
    });
}

fn complete_active_font_transition(world: &mut World) {
    let Some(transition) = world.get_resource::<ActiveFontTransition>() else {
        return;
    };
    let generation = transition.lease.generation;

    let Some(transition) = world.remove_resource::<ActiveFontTransition>() else {
        return;
    };
    if transition.source_family.is_some() {
        complete_font_refresh_lease(&transition.lease, &mut world.resource_mut::<FontRegistry>().assets);
    }
    world.resource_mut::<FontTransitionQueue>().complete_refresh(generation);
}

/// Reuse the identity of font data still owned by live layouts after local trimming.
fn preserve_live_font_sources(cache: &mut fontique::SourceCache) {
    // Bevy trims local source entries after a short idle age. Keep their blob
    // identity reusable while existing Parley layouts still own the data.
    cache.make_shared();
}

/// 注入系统字体到 FontCx 字体集合。
fn load_system_fonts(
    #[cfg(target_os = "ios")] mut fonts: ResMut<Assets<Font>>,
    #[cfg(target_os = "ios")] mut commands: Commands,
    mut font_cx: ResMut<FontCx>,
    mut registry: ResMut<FontRegistry>,
    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    fixture: Option<Res<crate::ui_fixture::PageFixture>>,
) {
    preserve_live_font_sources(&mut font_cx.source_cache);
    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    if let Some(fixture) = fixture {
        font_cx.collection.load_fonts_from_paths(&fixture.font_paths);
    } else {
        font_cx.collection.load_system_fonts();
    }
    #[cfg(all(
        not(target_os = "android"),
        any(target_os = "ios", not(all(feature = "ui-debug", debug_assertions)))
    ))]
    font_cx.collection.load_system_fonts();

    #[cfg(target_os = "ios")]
    {
        let path = crate::runtime_assets::desktop_asset_root().join(lianyin_asset_manifest::IOS_UI_FONT);
        match std::fs::read(path) {
            Ok(data) => {
                let font = Font::from_bytes(data);
                font_cx.collection.register_fonts(font.data.clone(), None);
                commands.insert_resource(IosBundledUiFont {
                    _handle: fonts.add(font),
                });
            }
            Err(error) => error!(%error, "Failed to read bundled iOS UI font"),
        }
    }

    #[cfg(target_os = "android")]
    {
        use std::path::Path;

        for dir in ANDROID_FONT_DIRS {
            let path = Path::new(dir);
            if path.exists() && path.is_dir() {
                font_cx.collection.load_fonts_from_paths([path]);
                info!(dir, "Android font directory scanned");
            } else {
                debug!(dir, "Android font directory not found");
            }
        }
    }

    let families = font_cx.collection.family_names().map(str::to_owned).collect::<Vec<_>>();
    let count = families.len();
    registry.replace_system_families(families);
    info!(count, "System fonts loaded into font collection");
}

/// 启动时应用用户设置：Auto > 推荐列表首个可用 family > Bevy 默认 fallback。
fn apply_initial_font(
    i18n: Res<crate::i18n::I18n>,
    store: Res<FrontendStore>,
    mut font_cx: ResMut<FontCx>,
    mut fonts: ResMut<Assets<Font>>,
    mut registry: ResMut<FontRegistry>,
    mut active: ResMut<ActiveUiFont>,
) {
    let settings = store.load_settings();
    let selection = settings_font_selection(&settings);
    let _ = apply_font_selection(
        &selection,
        &i18n.locale(),
        &mut font_cx,
        &mut fonts,
        &mut registry,
        &mut active,
    );
}

/// 处理运行时字体切换事件
fn handle_switch_font(event: On<SwitchFontEvent>, mut queue: ResMut<FontTransitionQueue>) {
    queue.enqueue_switch(event.selection.clone());
}

fn settings_font_selection(settings: &FrontendSettings) -> FontSelection {
    settings.font_selection.clone()
}

fn apply_font_selection(
    selection: &FontSelection,
    locale: &str,
    font_cx: &mut FontCx,
    fonts: &mut Assets<Font>,
    registry: &mut FontRegistry,
    active: &mut ActiveUiFont,
) -> ResolveFontOutcome {
    let resolved_auto_family = resolve_auto_font(font_cx, fonts, registry, locale, FontAssetOwner::Active);
    apply_font_selection_with_resolved_auto(selection, resolved_auto_family, font_cx, fonts, registry, active)
}

fn apply_font_selection_with_resolved_auto(
    selection: &FontSelection,
    resolved_auto_family: Option<String>,
    font_cx: &mut FontCx,
    fonts: &mut Assets<Font>,
    registry: &mut FontRegistry,
    active: &mut ActiveUiFont,
) -> ResolveFontOutcome {
    let auto_fallback = resolved_auto_family.clone();
    let resolved = match selection {
        FontSelection::Auto => resolved_auto_family.map(|family| (family, ActiveUiFontSource::Auto)),
        FontSelection::SystemFamily { family } => {
            if font_family_available(font_cx, family) {
                Some((family.clone(), ActiveUiFontSource::SystemFamily))
            } else {
                warn!(
                    family = family.as_str(),
                    "Selected system font is unavailable, falling back to auto font"
                );
                resolved_auto_family.map(|family| (family, ActiveUiFontSource::Auto))
            }
        }
        FontSelection::Imported { .. } => {
            warn!("Imported font selection is not implemented yet, falling back to auto font");
            resolved_auto_family.map(|family| (family, ActiveUiFontSource::ImportedFallback))
        }
    };

    match resolved {
        Some((family, source)) => {
            if active.family.as_deref() == Some(family.as_str()) {
                if let Some(fallback) = auto_fallback.as_deref()
                    && fallback != family
                    && let Some(entry) = registry.assets.entry_mut(fallback)
                {
                    entry.owners.remove(&FontAssetOwner::Active);
                }
                if active.source != source {
                    active.source = source;
                }
                debug!(family = family.as_str(), "UI font family already applied");
                return ResolveFontOutcome::Applied;
            }

            let handle = match registry
                .assets
                .acquire_family(family.as_str(), FontAssetOwner::Active, font_cx, fonts)
            {
                Ok(handle) => handle,
                Err(error) => {
                    error!(family = family.as_str(), error = %error, "Failed to load UI font asset");
                    if auto_fallback.as_deref().is_some_and(|fallback| fallback != family) {
                        return apply_font_selection_with_resolved_auto(
                            &FontSelection::Auto,
                            auto_fallback,
                            font_cx,
                            fonts,
                            registry,
                            active,
                        );
                    }
                    return ResolveFontOutcome::Failed;
                }
            };

            registry.assets.release_owner(&FontAssetOwner::Active);
            registry
                .assets
                .entry_mut(family.as_str())
                .expect("the acquired font family must remain catalogued")
                .owners
                .insert(FontAssetOwner::Active);
            set_active_font(active, Some(family.clone()), source, handle);
            info!(
                family = family.as_str(),
                version = active.version,
                "UI font family applied"
            );
            ResolveFontOutcome::Applied
        }
        None => {
            registry.assets.release_owner(&FontAssetOwner::Active);
            set_active_font(active, None, ActiveUiFontSource::Auto, Handle::<Font>::default());
            info!(
                version = active.version,
                "No preferred font found, using Bevy default font fallback"
            );
            ResolveFontOutcome::Applied
        }
    }
}

fn font_refresh_source(active: &ActiveUiFont) -> FontRefreshSource {
    FontRefreshSource {
        family: active.family.clone(),
        handle: active.handle.clone(),
    }
}

// Selection is event-driven; no discovery or file IO runs per frame.
fn choose_auto_font<T>(
    candidates: impl IntoIterator<Item = String>,
    mut load: impl FnMut(&str) -> Option<T>,
) -> Option<(String, T)> {
    candidates
        .into_iter()
        .find_map(|family| load(&family).map(|font| (family, font)))
}

#[cfg(any(test, target_os = "ios"))]
fn restore_bundled_han_fallback(font_cx: &mut FontCx) {
    let Some(family) = font_cx.collection.family_id("Noto Sans CJK SC") else {
        return;
    };
    for script in [*b"Hani", *b"Hans", *b"Hant"].map(fontique::Script::from_bytes) {
        if !font_cx.collection.fallback_families(script).any(|id| id == family) {
            font_cx.collection.append_fallbacks(script, std::iter::once(family));
        }
    }
}

#[cfg(target_os = "ios")]
fn maintain_bundled_han_fallback(mut font_cx: ResMut<FontCx>) {
    restore_bundled_han_fallback(&mut font_cx);
}

fn auto_font_candidates(locale: &str) -> Vec<&'static str> {
    if locale.starts_with("zh") {
        PREFERRED_FONTS.to_vec()
    } else {
        // Supported UI locales are zh-CN and en. Prefer a Latin UI face for en;
        // the existing platform list remains a final fallback.
        let mut families = vec![
            "Segoe UI",
            "Helvetica Neue",
            "Helvetica",
            "Arial",
            "Roboto",
            "Noto Sans",
            "DejaVu Sans",
            "Fira Mono",
        ];
        families.extend_from_slice(PREFERRED_FONTS);
        families
    }
}

fn resolve_auto_font(
    font_cx: &mut FontCx,
    fonts: &mut Assets<Font>,
    registry: &mut FontRegistry,
    locale: &str,
    owner: FontAssetOwner,
) -> Option<String> {
    // A language probe rejects obvious mismatches (e.g. Hiragino missing 涟).
    // It is not a claim of complete coverage of arbitrary track metadata;
    // per-glyph fallback remains owned by Bevy/Parley.
    let probe = if locale.starts_with("zh") {
        "涟音音乐播放暂停设置简体中文0123456789"
    } else {
        "LianYin Music Settings 0123456789"
    };
    let mut candidates = auto_font_candidates(locale)
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut discovered = font_cx
        .collection
        .family_names()
        .filter(|name| !name.starts_with('.') && *name != "LastResort")
        .map(str::to_owned)
        .collect::<Vec<_>>();
    discovered.sort();
    candidates.extend(discovered);
    let mut seen = HashSet::new();
    candidates.retain(|family| seen.insert(family.clone()));
    let chosen = choose_auto_font(candidates, |family| {
        let font = read_ui_font(font_cx, family, Some(probe)).ok()?;
        Some(
            registry
                .assets
                .acquire_family_handle(family, owner.clone(), || fonts.add(font)),
        )
    });
    if chosen.is_none() {
        warn!(
            locale,
            "No readable UI font covers the language probe; using default fallback"
        );
    }
    chosen.map(|(family, _)| family)
}

fn font_family_available(font_cx: &mut FontCx, family: &str) -> bool {
    font_cx
        .collection
        .family_by_name(family)
        .and_then(|family_info| family_info.default_font().map(|_| ()))
        .is_some()
}

fn load_uncached_ui_font_asset(
    font_cx: &mut FontCx,
    fonts: &mut Assets<Font>,
    family: &str,
) -> anyhow::Result<Handle<Font>> {
    let font = read_ui_font(font_cx, family, None)?;
    Ok(fonts.add(font))
}

fn read_ui_font(font_cx: &mut FontCx, family: &str, probe: Option<&str>) -> anyhow::Result<Font> {
    let family_info = font_cx
        .collection
        .family_by_name(family)
        .ok_or_else(|| anyhow::anyhow!("Font family not found: {family}"))?;

    let face = family_info
        .default_font()
        .ok_or_else(|| anyhow::anyhow!("Font family has no usable face: {family}"))?;

    let data = face
        .load(Some(&mut font_cx.source_cache))
        .ok_or_else(|| anyhow::anyhow!("Failed to read font data for: {family}"))?;

    if let Some(probe) = probe {
        let charmap = face
            .charmap_index()
            .charmap(data.as_ref())
            .ok_or_else(|| anyhow::anyhow!("Font has no readable character map: {family}"))?;
        anyhow::ensure!(
            probe.chars().all(|c| charmap.map(c).is_some_and(|glyph| glyph != 0)),
            "Font does not cover UI language probe: {family}"
        );
    }
    // Keep Fontique's mapped or shared bytes as the backing store for the asset.
    Ok(Font {
        data,
        alias: String::new(),
    })
}

fn set_active_font(
    active: &mut ActiveUiFont,
    family: Option<String>,
    source: ActiveUiFontSource,
    handle: Handle<Font>,
) {
    if active.family == family && active.source == source && active.handle.id() == handle.id() {
        return;
    }
    active.previous_handle = Some(active.handle.clone());
    active.family = family;
    active.source = source;
    active.handle = handle;
    active.version = active.version.saturating_add(1);
}

fn apply_active_ui_font_on_insert(
    insert: On<Insert<TextFont>>,
    active: Res<ActiveUiFont>,
    mut text_fonts: Query<&mut TextFont>,
) {
    let Ok(mut text_font) = text_fonts.get_mut(insert.entity) else {
        return;
    };
    if is_default_font_handle(&text_font.font) {
        text_font.font = FontSource::Handle(active.handle.clone());
    }
}

fn refresh_active_ui_font_handles(
    active: Res<ActiveUiFont>,
    mut text_fonts: Query<&mut TextFont, Without<FontPreviewText>>,
) {
    let previous_handle_id = active.previous_handle.as_ref().map(Handle::id);
    let active_handle_id = active.handle.id();

    for mut text_font in &mut text_fonts {
        let FontSource::Handle(handle) = &text_font.font else {
            continue;
        };

        let handle_id = handle.id();
        if (handle_id == Handle::<Font>::default().id() || Some(handle_id) == previous_handle_id)
            && handle_id != active_handle_id
        {
            text_font.font = FontSource::Handle(active.handle.clone());
        }
    }
}

fn is_default_font_handle(source: &FontSource) -> bool {
    let FontSource::Handle(handle) = source else {
        return false;
    };
    handle.id() == Handle::<Font>::default().id()
}

#[derive(Clone, Debug)]
struct FontRefreshSource {
    family: Option<String>,
    handle: Handle<Font>,
}

#[derive(Clone, Debug)]
enum ResolveFontOutcome {
    Applied,
    Failed,
}

fn begin_font_refresh_lease(
    generation: u64,
    family: &str,
    source_handle: Handle<Font>,
    catalog: &mut FontAssetCatalog,
) -> ActiveFontRefreshLease {
    if let Some(entry) = catalog.entry_mut(family) {
        entry.owners.insert(FontAssetOwner::Refresh(generation));
    }
    ActiveFontRefreshLease {
        generation,
        source_handle,
    }
}

fn complete_font_refresh_lease(lease: &ActiveFontRefreshLease, catalog: &mut FontAssetCatalog) {
    catalog.release_owner(&FontAssetOwner::Refresh(lease.generation));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // T1: source-cache lifetime only. The cache maps bytes without parsing a
    // font, so a tiny private file is sufficient; no system fonts are scanned.
    #[test]
    fn font_source_cache_preserves_live_identity_without_pinning() {
        use fontique::{SourceCache, SourceId, SourceInfo, SourceKind};

        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"font source lifetime fixture").unwrap();
        let source = SourceInfo::new(SourceId::new(), SourceKind::Path(file.path().into()));
        let mut cache = SourceCache::default();
        preserve_live_font_sources(&mut cache);
        let first = cache.get(&source).expect("fixture source");
        let weak = first.downgrade();
        cache.prune(0, false);
        let second = cache.get(&source).expect("source after local eviction");
        assert_eq!(
            first.id(),
            second.id(),
            "a live layout must keep the font data identity reusable"
        );
        drop(first);
        drop(second);
        cache.prune(0, false);
        assert!(
            weak.upgrade().is_none(),
            "the backing store must not pin unused font data"
        );
    }

    #[test]
    fn auto_font_han_fallback_survives_collection_rebuild() {
        let mut cx = FontCx::default();
        cx.collection = fontique::Collection::new(fontique::CollectionOptions {
            system_fonts: false,
            shared: false,
        });
        let font = Font::from_bytes(include_bytes!("../../assets/fonts/NotoSansCJKsc-Regular.otf").to_vec());
        for _ in 0..2 {
            cx.collection.register_fonts(font.data.clone(), None);
            restore_bundled_han_fallback(&mut cx);
            let family = cx.collection.family_id("Noto Sans CJK SC").expect("fixture family");
            assert!(
                cx.collection
                    .fallback_families(fontique::Script::from_bytes(*b"Hani"))
                    .any(|id| id == family)
            );
            cx.collection.clear();
        }
    }

    // T1: real font data and FontCx validate the cmap boundary; no system font
    // discovery result or installed font is used as an expected value.
    #[test]
    fn auto_font_probe_rejects_latin_only_font_for_chinese() {
        let mut font_cx = FontCx::default();
        let latin = Font::from_bytes(bevy::text::DEFAULT_FONT_DATA.to_vec());
        let cjk = Font::from_bytes(include_bytes!("../../assets/fonts/NotoSansCJKsc-Regular.otf").to_vec());
        font_cx.collection.register_fonts(latin.data, None);
        font_cx.collection.register_fonts(cjk.data, None);
        assert!(read_ui_font(&mut font_cx, "Fira Mono", Some("LianYin 0123")).is_ok());
        assert!(read_ui_font(&mut font_cx, "Fira Mono", Some("涟音")).is_err());
        assert!(read_ui_font(&mut font_cx, "Noto Sans CJK SC", Some("涟音音乐播放")).is_ok());
    }

    #[test]
    fn auto_font_retries_after_unreadable_candidate() {
        let result = choose_auto_font(["Broken".to_owned(), "Readable".to_owned()], |family| {
            (family == "Readable").then_some(7)
        });
        assert_eq!(result, Some(("Readable".to_owned(), 7)));
    }

    #[test]
    fn auto_font_candidates_follow_interface_language() {
        let chinese = auto_font_candidates("zh-CN");
        let english = auto_font_candidates("en");
        assert_ne!(
            chinese.first(),
            english.first(),
            "English must not inherit the CJK-first policy"
        );
        assert!(chinese.iter().any(|family| family.contains("Noto Sans CJK")));
        assert!(english.contains(&"Arial"));
    }

    use bevy::math::UVec2;
    use bevy::text::{EditableTextGeneration, FontAtlas, FontAtlasKey, FontSmoothing};

    fn test_font_handle(fonts: &mut Assets<Font>, seed: u8) -> Handle<Font> {
        fonts.add(Font::from_bytes(vec![seed]))
    }

    fn test_text_font(handle: Handle<Font>) -> TextFont {
        TextFont {
            font: FontSource::Handle(handle),
            ..default()
        }
    }

    #[test]
    fn font_dialog_preview_owner_transfers_to_one_family_and_releases() {
        let mut fonts = Assets::<Font>::default();
        let first = test_font_handle(&mut fonts, 211);
        let second = test_font_handle(&mut fonts, 212);
        let mut catalog = FontAssetCatalog::default();
        let owner = FontAssetOwner::DialogPreview(41);
        catalog.acquire_family_handle("First", owner.clone(), || first.clone());

        let resolved = resolve_font_dialog_preview_with_loader(
            &FontSelection::SystemFamily {
                family: "Second".to_owned(),
            },
            41,
            None,
            true,
            &mut catalog,
            |family| {
                assert_eq!(family, "Second");
                Ok(second.clone())
            },
        )
        .expect("the available family should resolve");

        assert_eq!(resolved.resolved.family.as_deref(), Some("Second"));
        assert_eq!(resolved.resolved.handle.id(), second.id());
        retire_font_dialog_preview_assets(&mut fonts, resolved.retired);
        assert!(catalog.entries.get("First").is_none());
        assert!(fonts.get(first.id()).is_none());
        assert!(catalog.entries.get("Second").unwrap().owners.contains(&owner));
        assert!(fonts.get(second.id()).is_some());
        assert_eq!(
            catalog
                .entries
                .values()
                .filter(|entry| entry.owners.contains(&owner))
                .count(),
            1
        );

        catalog.acquire_family_handle("Second", FontAssetOwner::Active, || {
            panic!("the already catalogued target must be reused")
        });
        let retired = release_font_dialog_preview_owner(&mut catalog, 41);
        retire_font_dialog_preview_assets(&mut fonts, retired);
        assert!(catalog.entries.values().all(|entry| !entry.owners.contains(&owner)));
        assert!(catalog.entries.get("Second").is_some());
        assert!(fonts.get(second.id()).is_some());
        assert!(
            catalog
                .entries
                .get("Second")
                .unwrap()
                .owners
                .contains(&FontAssetOwner::Active)
        );
    }

    #[test]
    fn font_dialog_preview_resolution_does_not_mutate_active_font_or_transition_queue() {
        let mut fonts = Assets::<Font>::default();
        let active_handle = test_font_handle(&mut fonts, 213);
        let preview_handle = test_font_handle(&mut fonts, 214);
        let active = ActiveUiFont {
            family: Some("Active".to_owned()),
            source: ActiveUiFontSource::SystemFamily,
            version: 9,
            handle: active_handle.clone(),
            previous_handle: None,
        };
        let mut queue = FontTransitionQueue::default();
        queue.enqueue_switch(FontSelection::Auto);
        let queue_before = (
            queue.pending.as_ref().map(|request| request.generation),
            queue.latest_generation,
            queue.refresh.is_some(),
        );
        let mut catalog = FontAssetCatalog::default();
        catalog.acquire_family_handle("Active", FontAssetOwner::Active, || active_handle.clone());

        let resolved = resolve_font_dialog_preview_with_loader(
            &FontSelection::SystemFamily {
                family: "Preview".to_owned(),
            },
            42,
            None,
            true,
            &mut catalog,
            |_| Ok(preview_handle.clone()),
        )
        .expect("the available preview family should resolve");

        assert_eq!(resolved.resolved.handle.id(), preview_handle.id());
        assert!(resolved.retired.is_empty());
        assert_eq!(active.family.as_deref(), Some("Active"));
        assert_eq!(active.handle.id(), active_handle.id());
        assert_eq!(active.version, 9);
        assert!(active.previous_handle.is_none());
        assert_eq!(
            (
                queue.pending.as_ref().map(|request| request.generation),
                queue.latest_generation,
                queue.refresh.is_some(),
            ),
            queue_before
        );
        assert!(
            catalog
                .entries
                .get("Active")
                .unwrap()
                .owners
                .contains(&FontAssetOwner::Active)
        );
    }

    #[test]
    fn font_dialog_preview_default_auto_has_no_catalog_owner() {
        let mut fonts = Assets::<Font>::default();
        let previous = test_font_handle(&mut fonts, 218);
        let mut catalog = FontAssetCatalog::default();
        let owner = FontAssetOwner::DialogPreview(43);
        catalog.acquire_family_handle("Previous", owner.clone(), || previous.clone());

        let resolved = resolve_font_dialog_preview_with_loader(
            &FontSelection::Auto,
            43,
            None,
            false,
            &mut catalog,
            |_| -> Result<Handle<Font>, String> {
                panic!("Auto without a recommended family must not invoke the loader")
            },
        )
        .expect("Auto without a recommendation should use the default UUID handle");

        assert_eq!(resolved.resolved.family, None);
        assert_eq!(resolved.resolved.handle.id(), Handle::<Font>::default().id());
        retire_font_dialog_preview_assets(&mut fonts, resolved.retired);
        assert!(catalog.entries.is_empty());
        assert!(fonts.get(previous.id()).is_none());

        let retained = test_font_handle(&mut fonts, 219);
        let retained_owner = FontAssetOwner::DialogPreview(143);
        catalog.acquire_family_handle("Retained", retained_owner.clone(), || retained.clone());
        catalog.acquire_family_handle("Retained", FontAssetOwner::Refresh(88), || {
            panic!("the already catalogued candidate must be reused")
        });

        let resolved = resolve_font_dialog_preview_with_loader(
            &FontSelection::Auto,
            143,
            None,
            false,
            &mut catalog,
            |_| -> Result<Handle<Font>, String> {
                panic!("Auto without a recommended family must not invoke the loader")
            },
        )
        .expect("Auto without a recommendation should release the prior candidate");
        retire_font_dialog_preview_assets(&mut fonts, resolved.retired);

        let retained_entry = catalog
            .entries
            .get("Retained")
            .expect("Refresh owner must retain the entry");
        assert!(!retained_entry.owners.contains(&retained_owner));
        assert!(retained_entry.owners.contains(&FontAssetOwner::Refresh(88)));
        assert!(fonts.get(retained.id()).is_some());
    }

    #[test]
    fn font_dialog_preview_strict_failure_keeps_previous_owner() {
        let mut fonts = Assets::<Font>::default();
        let previous = test_font_handle(&mut fonts, 215);
        let mut catalog = FontAssetCatalog::default();
        let owner = FontAssetOwner::DialogPreview(44);
        catalog.acquire_family_handle("Previous", owner.clone(), || previous.clone());

        let result = resolve_font_dialog_preview_with_loader(
            &FontSelection::SystemFamily {
                family: "Missing".to_owned(),
            },
            44,
            None,
            false,
            &mut catalog,
            |_| -> Result<Handle<Font>, String> { panic!("an unavailable family must fail before loading") },
        );

        assert_eq!(
            result.unwrap_err(),
            FontDialogPreviewFailure::UnavailableSystemFamily("Missing".to_owned())
        );
        let previous_entry = catalog.entries.get("Previous").unwrap();
        assert_eq!(previous_entry.handle.id(), previous.id());
        assert!(previous_entry.owners.contains(&owner));
        assert_eq!(
            catalog
                .entries
                .values()
                .filter(|entry| entry.owners.contains(&owner))
                .count(),
            1
        );

        let result = resolve_font_dialog_preview_with_loader(
            &FontSelection::SystemFamily {
                family: "Broken".to_owned(),
            },
            44,
            None,
            true,
            &mut catalog,
            |_| Err("synthetic load failure".to_owned()),
        );

        assert_eq!(
            result.unwrap_err(),
            FontDialogPreviewFailure::LoadFailed {
                family: "Broken".to_owned(),
                message: "synthetic load failure".to_owned(),
            }
        );
        assert!(catalog.entries.get("Broken").is_none());
        assert!(catalog.entries.get("Previous").unwrap().owners.contains(&owner));
    }

    #[test]
    fn font_dialog_preview_release_is_scoped_to_one_session() {
        let mut fonts = Assets::<Font>::default();
        let first = test_font_handle(&mut fonts, 216);
        let second = test_font_handle(&mut fonts, 217);
        let first_owner = FontAssetOwner::DialogPreview(45);
        let second_owner = FontAssetOwner::DialogPreview(46);
        let mut catalog = FontAssetCatalog::default();
        catalog.acquire_family_handle("First", first_owner.clone(), || first.clone());
        catalog.acquire_family_handle("Second", second_owner.clone(), || second.clone());

        let retired = release_font_dialog_preview_owner(&mut catalog, 45);
        retire_font_dialog_preview_assets(&mut fonts, retired);

        assert!(catalog.entries.get("First").is_none());
        assert!(fonts.get(first.id()).is_none());
        assert!(catalog.entries.get("Second").unwrap().owners.contains(&second_owner));
        assert!(fonts.get(second.id()).is_some());

        let shared = test_font_handle(&mut fonts, 220);
        let released_owner = FontAssetOwner::DialogPreview(55);
        let retained_owner = FontAssetOwner::DialogPreview(56);
        catalog.acquire_family_handle("Shared", released_owner.clone(), || shared.clone());
        catalog.acquire_family_handle("Shared", retained_owner.clone(), || {
            panic!("the shared family must reuse its catalogued handle")
        });

        let retired = release_font_dialog_preview_owner(&mut catalog, 55);
        retire_font_dialog_preview_assets(&mut fonts, retired);

        let shared_entry = catalog
            .entries
            .get("Shared")
            .expect("the other session must retain the entry");
        assert!(!shared_entry.owners.contains(&released_owner));
        assert!(shared_entry.owners.contains(&retained_owner));
        assert!(fonts.get(shared.id()).is_some());
    }

    #[test]
    fn font_asset_catalog_reuses_one_handle_per_family() {
        let mut catalog = FontAssetCatalog::default();
        let mut fonts = Assets::<Font>::default();
        let first_candidate = test_font_handle(&mut fonts, 1);
        let second_candidate = test_font_handle(&mut fonts, 2);

        let first = catalog.acquire_family_handle("Example Sans", FontAssetOwner::DialogPreview(7), || {
            first_candidate.clone()
        });
        let reused = catalog.acquire_family_handle("Example Sans", FontAssetOwner::Refresh(11), || second_candidate);

        assert_eq!(first.id(), reused.id());
        assert_eq!(catalog.entries.len(), 1);
        assert_eq!(catalog.entries.get("Example Sans").unwrap().owners.len(), 2);
    }

    fn switch(generation: u64, family: &str) -> PendingFontSwitch {
        PendingFontSwitch {
            generation,
            selection: FontSelection::SystemFamily {
                family: family.to_owned(),
            },
        }
    }

    #[test]
    fn font_transition_same_frame_switch_coalesces_to_latest_request() {
        let mut queue = FontTransitionQueue::default();
        queue.enqueue(switch(1, "Switch A"));
        queue.enqueue(switch(2, "Switch B"));

        let Some(PendingFontSwitch { generation, selection }) = queue.take_next() else {
            panic!("latest switch must remain queued");
        };

        assert_eq!(generation, 2);
        assert_eq!(
            selection,
            FontSelection::SystemFamily {
                family: "Switch B".to_owned(),
            }
        );
        assert!(queue.take_next().is_none());
    }

    #[test]
    fn font_transition_active_refresh_lease_blocks_next_transition() {
        let mut queue = FontTransitionQueue::default();
        queue.enqueue(switch(1, "Switch A"));
        let mut fonts = Assets::<Font>::default();
        let source_handle = test_font_handle(&mut fonts, 31);
        queue.begin_refresh(ActiveFontRefreshLease {
            generation: 1,
            source_handle,
        });

        assert!(queue.take_next().is_none());

        let completed = queue.complete_refresh(1).expect("matching lease must complete");
        assert_eq!(completed.generation, 1);
        assert!(queue.take_next().is_some());
    }

    #[test]
    fn font_transition_discards_stale_generation() {
        let mut queue = FontTransitionQueue::default();
        queue.enqueue(switch(8, "Old"));
        queue.enqueue(switch(9, "Current"));
        queue.enqueue(switch(8, "Stale"));

        let next = queue.take_next().expect("latest request must survive");
        assert_eq!(next.generation, 9);
        assert_eq!(
            next.selection,
            FontSelection::SystemFamily {
                family: "Current".to_owned(),
            }
        );
        assert!(queue.take_next().is_none());
    }

    #[test]
    fn font_refresh_lease_pins_source_until_completion() {
        let mut catalog = FontAssetCatalog::default();
        let mut fonts = Assets::<Font>::default();
        let source_handle = test_font_handle(&mut fonts, 101);
        catalog.acquire_family_handle("Pinned Source", FontAssetOwner::Active, || source_handle.clone());

        let lease = begin_font_refresh_lease(12, "Pinned Source", source_handle.clone(), &mut catalog);
        catalog.release_owner(&FontAssetOwner::Active);

        assert!(
            catalog
                .entries
                .get("Pinned Source")
                .unwrap()
                .owners
                .contains(&FontAssetOwner::Refresh(12))
        );
        assert_eq!(lease.source_handle.id(), source_handle.id());

        complete_font_refresh_lease(&lease, &mut catalog);
        assert!(catalog.entries.get("Pinned Source").unwrap().owners.is_empty());
    }

    #[test]
    fn font_refresh_excludes_preview_text_from_global_rewrite() {
        let mut fonts = Assets::<Font>::default();
        let old_handle = test_font_handle(&mut fonts, 201);
        let new_handle = test_font_handle(&mut fonts, 202);
        let mut app = App::new();
        app.insert_resource(ActiveUiFont {
            family: Some("New".to_owned()),
            source: ActiveUiFontSource::SystemFamily,
            version: 2,
            handle: new_handle.clone(),
            previous_handle: Some(old_handle.clone()),
        });
        app.add_systems(Update, refresh_active_ui_font_handles);
        let regular = app.world_mut().spawn(test_text_font(old_handle.clone())).id();
        let preview = app
            .world_mut()
            .spawn((test_text_font(old_handle.clone()), FontPreviewText))
            .id();

        app.update();

        let world = app.world();
        assert_eq!(
            world.get::<TextFont>(regular).unwrap().font,
            FontSource::Handle(new_handle)
        );
        assert_eq!(
            world.get::<TextFont>(preview).unwrap().font,
            FontSource::Handle(old_handle)
        );
    }

    #[test]
    fn font_transition_a_b_c_complete_serially_without_losing_previous_handle() {
        let mut active = ActiveUiFont::default();
        let mut fonts = Assets::<Font>::default();
        let handles = [
            test_font_handle(&mut fonts, 51),
            test_font_handle(&mut fonts, 52),
            test_font_handle(&mut fonts, 53),
        ];

        for (index, handle) in handles.iter().enumerate() {
            let before = active.handle.clone();
            set_active_font(
                &mut active,
                Some(format!("Family {index}")),
                ActiveUiFontSource::SystemFamily,
                handle.clone(),
            );
            let lease = ActiveFontRefreshLease {
                generation: index as u64 + 1,
                source_handle: before.clone(),
            };
            assert_eq!(active.previous_handle.as_ref().unwrap().id(), before.id());
            assert_eq!(lease.source_handle.id(), before.id());
        }

        assert_eq!(active.version, 3);
        assert_eq!(active.handle.id(), handles[2].id());
        assert_eq!(active.previous_handle.as_ref().unwrap().id(), handles[1].id());
    }

    #[derive(Resource, Default)]
    struct TransitionApplyCount(usize);

    // T2: actual registered runtime; no fonts, IO or render plugins are needed
    // when the queue is empty. A no-op drain must not mark it changed.
    #[test]
    fn idle_font_transition_gate_keeps_registered_empty_queue_unchanged() {
        let mut app = App::new();
        configure_font_transition_runtime(&mut app);
        app.world_mut().clear_trackers();
        app.world_mut().run_schedule(Update);
        assert!(!app.world().is_resource_changed::<FontTransitionQueue>());
    }

    // T1: real queue, lease lifecycle and readiness condition. Only font
    // resolution is replaced, avoiding OS fonts while preserving consumption.
    #[test]
    fn idle_font_transition_gate_resumes_late_requests_after_refresh() {
        let mut world = World::new();
        world.init_resource::<FontTransitionQueue>();
        world.init_resource::<FontRegistry>();
        world.init_resource::<ActiveUiFont>();
        world.init_resource::<TransitionApplyCount>();
        let mut schedule = Schedule::new(Update);
        schedule.add_systems(
            (|world: &mut World| {
                process_font_transition_with(world, |world, _| {
                    world.resource_mut::<TransitionApplyCount>().0 += 1;
                    world.resource_mut::<ActiveUiFont>().version += 1;
                    ResolveFontOutcome::Applied
                });
            })
            .run_if(font_transition_ready),
        );
        schedule.run(&mut world);
        world.resource_mut::<FontTransitionQueue>().enqueue(switch(1, "A"));
        schedule.run(&mut world);
        assert_eq!(world.resource::<TransitionApplyCount>().0, 1);
        let last_run = schedule.systems().unwrap().next().unwrap().1.get_last_run();
        world.resource_mut::<FontTransitionQueue>().enqueue(switch(2, "B"));
        schedule.run(&mut world);
        assert_eq!(schedule.systems().unwrap().next().unwrap().1.get_last_run(), last_run);
        assert_eq!(world.resource::<TransitionApplyCount>().0, 1);
        complete_active_font_transition(&mut world);
        schedule.run(&mut world);
        assert_eq!(world.resource::<TransitionApplyCount>().0, 2);
        assert!(world.resource::<FontTransitionQueue>().pending.is_none());
        assert_eq!(world.resource::<ActiveFontTransition>().lease.generation, 2);
    }

    #[test]
    fn font_transition_process_family_source_pins_refresh_owner_and_blocks_next_switch() {
        let mut fonts = Assets::<Font>::default();
        let source_handle = test_font_handle(&mut fonts, 63);
        let target_a_handle = test_font_handle(&mut fonts, 64);
        let target_b_handle = test_font_handle(&mut fonts, 65);
        let mut registry = FontRegistry::default();
        registry
            .assets
            .acquire_family_handle("Source", FontAssetOwner::Active, || source_handle.clone());
        let mut queue = FontTransitionQueue::default();
        queue.enqueue(switch(1, "Target A"));
        let mut world = World::new();
        world.insert_resource(registry);
        world.insert_resource(queue);
        world.insert_resource(ActiveUiFont {
            family: Some("Source".to_owned()),
            source: ActiveUiFontSource::SystemFamily,
            version: 7,
            handle: source_handle.clone(),
            previous_handle: None,
        });
        world.init_resource::<TransitionApplyCount>();

        process_font_transition_with(&mut world, |world, selection| {
            assert_eq!(
                selection,
                &FontSelection::SystemFamily {
                    family: "Target A".to_owned(),
                }
            );
            world.resource_mut::<TransitionApplyCount>().0 += 1;
            {
                let mut registry = world.resource_mut::<FontRegistry>();
                registry.assets.release_owner(&FontAssetOwner::Active);
                registry
                    .assets
                    .acquire_family_handle("Target A", FontAssetOwner::Active, || target_a_handle.clone());
            }
            let mut active = world.resource_mut::<ActiveUiFont>();
            set_active_font(
                &mut active,
                Some("Target A".to_owned()),
                ActiveUiFontSource::SystemFamily,
                target_a_handle.clone(),
            );
            ResolveFontOutcome::Applied
        });

        assert_eq!(world.resource::<TransitionApplyCount>().0, 1);
        let transition = world.resource::<ActiveFontTransition>();
        assert_eq!(transition.lease.source_handle.id(), source_handle.id());
        assert_eq!(transition.source_family.as_deref(), Some("Source"));
        assert!(
            world
                .resource::<FontRegistry>()
                .assets
                .entries
                .get("Source")
                .unwrap()
                .owners
                .contains(&FontAssetOwner::Refresh(8))
        );

        world
            .resource_mut::<FontTransitionQueue>()
            .enqueue(switch(2, "Target B"));
        process_font_transition_with(&mut world, |world, _selection| {
            world.resource_mut::<TransitionApplyCount>().0 += 1;
            panic!("the next switch must not apply while the source lease is active")
        });
        assert_eq!(world.resource::<TransitionApplyCount>().0, 1);
        assert_eq!(world.resource::<ActiveUiFont>().handle.id(), target_a_handle.id());

        complete_active_font_transition(&mut world);
        assert!(
            !world
                .resource::<FontRegistry>()
                .assets
                .entries
                .get("Source")
                .unwrap()
                .owners
                .contains(&FontAssetOwner::Refresh(8))
        );

        process_font_transition_with(&mut world, |world, selection| {
            assert_eq!(
                selection,
                &FontSelection::SystemFamily {
                    family: "Target B".to_owned(),
                }
            );
            world.resource_mut::<TransitionApplyCount>().0 += 1;
            {
                let mut registry = world.resource_mut::<FontRegistry>();
                registry.assets.release_owner(&FontAssetOwner::Active);
                registry
                    .assets
                    .acquire_family_handle("Target B", FontAssetOwner::Active, || target_b_handle.clone());
            }
            let mut active = world.resource_mut::<ActiveUiFont>();
            set_active_font(
                &mut active,
                Some("Target B".to_owned()),
                ActiveUiFontSource::SystemFamily,
                target_b_handle.clone(),
            );
            ResolveFontOutcome::Applied
        });

        assert_eq!(world.resource::<TransitionApplyCount>().0, 2);
        assert_eq!(world.resource::<ActiveUiFont>().handle.id(), target_b_handle.id());
        assert_eq!(
            world.resource::<ActiveFontTransition>().lease.source_handle.id(),
            target_a_handle.id()
        );
    }

    #[test]
    fn font_transition_process_default_uuid_source_keeps_handle_leased_until_completion() {
        let default_handle = Handle::<Font>::default();
        let mut fonts = Assets::<Font>::default();
        let target_handle = test_font_handle(&mut fonts, 66);
        let mut queue = FontTransitionQueue::default();
        queue.enqueue(switch(1, "Target"));
        let mut world = World::new();
        world.insert_resource(FontRegistry::default());
        world.insert_resource(queue);
        world.insert_resource(ActiveUiFont {
            family: None,
            source: ActiveUiFontSource::Auto,
            version: 4,
            handle: default_handle.clone(),
            previous_handle: None,
        });

        process_font_transition_with(&mut world, |world, _selection| {
            let mut active = world.resource_mut::<ActiveUiFont>();
            set_active_font(
                &mut active,
                Some("Target".to_owned()),
                ActiveUiFontSource::SystemFamily,
                target_handle.clone(),
            );
            ResolveFontOutcome::Applied
        });

        let transition = world.resource::<ActiveFontTransition>();
        assert_eq!(transition.source_family, None);
        assert_eq!(transition.lease.source_handle.id(), default_handle.id());
        assert_eq!(world.resource::<ActiveUiFont>().handle.id(), target_handle.id());
        assert_eq!(
            world.resource::<ActiveUiFont>().previous_handle.as_ref().unwrap().id(),
            default_handle.id()
        );

        complete_active_font_transition(&mut world);

        assert!(world.get_resource::<ActiveFontTransition>().is_none());
        assert!(world.resource::<FontTransitionQueue>().refresh.is_none());
    }

    #[test]
    fn font_transition_switch_event_observer_queues_behind_existing_lease() {
        let mut fonts = Assets::<Font>::default();
        let source_handle = test_font_handle(&mut fonts, 62);
        let mut queue = FontTransitionQueue::default();
        queue.begin_refresh(ActiveFontRefreshLease {
            generation: 4,
            source_handle,
        });

        let mut app = App::new();
        app.insert_resource(queue).add_observer(handle_switch_font);
        app.world_mut().trigger(SwitchFontEvent {
            selection: FontSelection::Auto,
        });

        {
            let mut queue = app.world_mut().resource_mut::<FontTransitionQueue>();
            assert!(queue.pending.is_some());
            assert!(queue.take_next().is_none());
            queue
                .complete_refresh(4)
                .expect("the matching source lease must complete");
        }

        assert!(matches!(
            app.world_mut().resource_mut::<FontTransitionQueue>().take_next(),
            Some(PendingFontSwitch {
                generation: 1,
                selection: FontSelection::Auto,
            })
        ));
    }

    // T2/default: an App and PostUpdate schedule are required to prove the
    // change-tick invalidation contract; the fixture is hermetic and uses a
    // 4x4 atlas, so it does not allocate the production budget.
    fn font_atlas_budget_test_app(budget: u64) -> (App, Entity, Entity, u64) {
        let mut app = App::new();
        app.insert_resource(Assets::<Image>::default())
            .insert_resource(FontAtlasSet::default())
            .insert_resource(UiFontAtlasBudgetBytes(budget))
            .add_systems(PostUpdate, maintain_ui_font_atlas_budget.in_set(UiSystems::Prepare));

        let atlas = {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            FontAtlas::new(&mut images, UVec2::splat(4), FontSmoothing::AntiAliased)
        };
        let atlas_bytes = app
            .world()
            .resource::<Assets<Image>>()
            .get(&atlas.texture)
            .and_then(|image| image.data.as_ref())
            .map(|data| data.len() as u64)
            .expect("test atlas image data should be resident");
        app.world_mut().resource_mut::<FontAtlasSet>().insert(
            FontAtlasKey {
                id: 1,
                index: 0,
                font_size_bits: 16.0f32.to_bits(),
                variations_hash: 0,
                hinting: FontHinting::Enabled,
                font_smoothing: FontSmoothing::AntiAliased,
            },
            vec![atlas],
        );

        let ui_text = app.world_mut().spawn(Text::new("ui text")).id();
        let editable_text = app
            .world_mut()
            .spawn((EditableText::new("editable"), FontHinting::Enabled))
            .id();
        app.world_mut().clear_trackers();
        (app, ui_text, editable_text, atlas_bytes)
    }

    #[test]
    fn font_atlas_budget_clear_invalidates_ui_text_and_editable_text() {
        let (mut app, ui_text, editable_text, _) = font_atlas_budget_test_app(1);
        let generation_before = app.world().get::<EditableTextGeneration>(editable_text).copied();
        app.world_mut().clear_trackers();

        app.world_mut().run_schedule(PostUpdate);

        assert!(app.world().resource::<FontAtlasSet>().is_empty());
        assert!(
            app.world()
                .entity(ui_text)
                .get_ref::<Text>()
                .expect("UI text")
                .is_changed()
        );
        assert!(
            app.world()
                .entity(editable_text)
                .get_ref::<FontHinting>()
                .expect("editable text hinting")
                .is_changed()
        );
        assert!(
            app.world().get::<EditableTextGeneration>(editable_text).copied() == generation_before,
            "clearing the atlas must not change editable text generation"
        );
    }

    #[test]
    fn font_atlas_budget_equal_limit_keeps_existing_atlases() {
        let (mut app, ui_text, editable_text, atlas_bytes) = font_atlas_budget_test_app(u64::MAX);
        let generation_before = app.world().get::<EditableTextGeneration>(editable_text).copied();
        *app.world_mut().resource_mut::<UiFontAtlasBudgetBytes>() = UiFontAtlasBudgetBytes(atlas_bytes);
        app.world_mut().clear_trackers();

        let total_before = {
            let world = app.world();
            world
                .resource::<FontAtlasSet>()
                .total_bytes(world.resource::<Assets<Image>>())
        };
        assert_eq!(total_before, atlas_bytes);

        app.world_mut().run_schedule(PostUpdate);

        let total_after = {
            let world = app.world();
            world
                .resource::<FontAtlasSet>()
                .total_bytes(world.resource::<Assets<Image>>())
        };
        assert_eq!(total_after, atlas_bytes);
        assert!(!app.world().resource::<FontAtlasSet>().is_empty());
        assert!(
            !app.world()
                .entity(ui_text)
                .get_ref::<Text>()
                .expect("UI text")
                .is_changed()
        );
        assert!(
            !app.world()
                .entity(editable_text)
                .get_ref::<FontHinting>()
                .expect("editable text hinting")
                .is_changed()
        );
        assert!(
            app.world().get::<EditableTextGeneration>(editable_text).copied() == generation_before,
            "the budget check must not change editable text generation"
        );
    }
}
