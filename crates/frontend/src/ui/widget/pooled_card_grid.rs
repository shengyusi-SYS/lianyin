//! # 池化虚拟卡片网格组件
//!
//! 高性能虚拟网格实现，使用实体池来复用卡片实体。
//! 基于 `pooled_list` 的行级虚拟化思路，将卡片按行分组，
//! 仅渲染可见行的卡片并在滚动时复用。
//!
//! ## 核心概念
//!
//! - **行虚拟化**：每行包含 N 张卡片，仅渲染可见行+缓冲行
//! - **数据绑定**：通过 `NeedCardRebind` 通知具体卡片更新内容
//! - **异步封面**：通过 channel 在后台线程加载封面，主线程接收结果
//! - **自适应列数**：根据容器宽度和卡片宽度自动计算列数（暂使用固定列数）
//!
//! ## 使用方式
//!
//! 1. 将卡片数据放入 `LocalCardItems` 组件
//! 2. 将组件挂到 `PooledCardGrid` 容器（带 ScrollPosition）
//! 3. 用 `create_pooled_card` 创建初始可见卡片
//! 4. 系统自动处理滚动复用和 `NeedCardRebind` 通知
//! 5. `card_rebind_system` 更新卡片文本和封面状态
//! 6. `spawn_card_cover_tasks` / `handle_card_cover_results` 异步加载封面

#[cfg(test)]
mod artist_cover_tests;
mod binding;
mod card_builder;
mod cover_tasks;
mod geometry;
mod state;
mod systems;
mod update;

use crate::router_setup::*;
use bevy::prelude::*;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::HashSet;

use crate::ui::catalog_source::{DetailRouteTarget, detail_route};

// Re-exports for external consumers
pub use binding::PooledCardGridBinding;
pub(crate) use card_builder::create_catalog_card;
pub use card_builder::{PooledCardGridBundle, create_pooled_card};
pub use cover_tasks::{card_item_requests_remote_cover, should_attempt_cover_load};
pub use geometry::{
    calculate_columns, card_grid_content_height, card_position, fluid_desktop_card_geometry,
    initial_card_visible_range, locked_mobile_two_column_geometry, visible_card_range,
};
pub(crate) use geometry::{card_dimensions, catalog_card_layout, library_folder_layout};
pub use state::{MobileLockState, PooledCardGridState, ResolvedCardLayout};

// ============================================================================
// 几何解析
// ============================================================================

/// 一次解析得到的可见区几何指标。
pub struct GridMetrics {
    pub scroll_top: f32,
    pub container_height: f32,
    pub container_width: f32,
}

/// 根据 `PooledCardGridBinding` 解析 scroll/viewport/自身几何，返回统一指标。
///
/// 失败（所需组件缺失）时返回 `None`，调用者应跳过本帧该 grid。
pub fn resolve_grid_metrics(
    binding: &PooledCardGridBinding,
    own_scroll: Option<&ScrollPosition>,
    own_computed: Option<&ComputedNode>,
    own_gt: Option<&UiGlobalTransform>,
    q_scroll: &Query<&ScrollPosition>,
    q_computed: &Query<&ComputedNode>,
    q_gt: &Query<&UiGlobalTransform>,
) -> Option<GridMetrics> {
    match binding {
        PooledCardGridBinding::SelfOwned => {
            let scroll = own_scroll?;
            let computed = own_computed?;
            let isf = computed.inverse_scale_factor();
            Some(GridMetrics {
                scroll_top: ui_widget::effective_scroll_position(scroll, computed).y,
                container_height: computed.size().y * isf,
                container_width: computed_content_width(computed),
            })
        }
        PooledCardGridBinding::External {
            scroll_owner,
            viewport_owner,
        } => {
            let scroll = q_scroll.get(*scroll_owner).ok()?;
            let viewport_computed = q_computed.get(*viewport_owner).ok()?;
            let viewport_gt = q_gt.get(*viewport_owner).ok()?;
            let list_computed = own_computed?;
            let list_gt = own_gt?;

            let viewport_isf = viewport_computed.inverse_scale_factor();
            let content_inset = viewport_computed.content_inset();
            let viewport_height =
                (viewport_computed.size().y - content_inset.min_inset.y - content_inset.max_inset.y) * viewport_isf;
            let viewport_content_start =
                viewport_gt.translation.y - viewport_computed.size().y * 0.5 + content_inset.min_inset.y;
            let layout_scroll = viewport_computed.scroll_position.y;

            let list_isf = list_computed.inverse_scale_factor();
            let list_height = list_computed.size().y * list_isf;
            let list_width = computed_content_width(list_computed);
            let list_start = list_gt.translation.y - list_computed.size().y * 0.5;
            let list_start_in_content = (list_start - viewport_content_start + layout_scroll) * viewport_isf;
            let list_end_in_content = list_start_in_content + list_height;

            let scroll_top = ui_widget::effective_scroll_position(scroll, viewport_computed).y;
            let relative_scroll_top = (scroll_top - list_start_in_content).max(0.0);
            let visible_start = scroll_top.max(list_start_in_content);
            let visible_end = (scroll_top + viewport_height).min(list_end_in_content);
            let visible_height = (visible_end - visible_start).max(0.0);

            Some(GridMetrics {
                scroll_top: relative_scroll_top,
                container_height: visible_height,
                container_width: list_width,
            })
        }
    }
}

fn computed_content_width(computed: &ComputedNode) -> f32 {
    let content_inset = computed.content_inset();
    (computed.size().x - content_inset.min_inset.x - content_inset.max_inset.x) * computed.inverse_scale_factor()
}

// ============================================================================
// 常量
// ============================================================================

/// 卡片尺寸参数
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardDimensions {
    pub width: f32,
    pub height: f32,
    pub gap: f32,
    pub row_gap: f32,
}

impl Default for CardDimensions {
    fn default() -> Self {
        CARD_DIMS_DESKTOP
    }
}

/// 桌面端卡片尺寸
pub const CARD_DIMS_DESKTOP: CardDimensions = CardDimensions {
    width: 180.0,
    height: 228.0,
    gap: 24.0,
    row_gap: 24.0,
};

/// 移动端卡片尺寸
pub const CARD_DIMS_MOBILE: CardDimensions = CardDimensions {
    width: 150.0,
    height: 198.0,
    gap: 12.0,
    row_gap: 12.0,
};

const CARD_DIMS_LIBRARY_FOLDER: CardDimensions = CardDimensions {
    width: 240.0,
    height: 64.0,
    gap: 8.0,
    row_gap: 8.0,
};

/// 默认列数
pub const DEFAULT_COLUMNS: usize = 5;

// ============================================================================
// 插件
// ============================================================================

pub struct PooledCardGridPlugin;
impl Plugin for PooledCardGridPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<super::cover_images::CoverImagesPlugin>() {
            app.add_plugins(super::cover_images::CoverImagesPlugin);
        }
        app.init_resource::<CardCoverChannel>()
            .add_systems(
                Update,
                (
                    update::pooled_card_grid_breakpoint_system
                        .run_if(resource_changed::<crate::ui::viewport::ViewportSize>),
                    update::pooled_card_grid_resize_system,
                    update::pooled_card_grid_system,
                    systems::expand_pool_system,
                    systems::card_rebind_system,
                    systems::refresh_folder_details_visibility.after(systems::card_rebind_system),
                    cover_tasks::request_catalog_covers,
                    cover_tasks::handle_card_cover_results,
                )
                    .chain(),
            )
            .add_observer(cover_tasks::on_cover_settled)
            .add_systems(
                PostUpdate,
                cover_tasks::spawn_card_cover_tasks
                    .after(bevy::ui::UiSystems::Layout)
                    .after(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
            )
            .add_observer(systems::on_card_click);
        info!("PooledCardGridPlugin initialized");
    }
}

// ============================================================================
// 数据类型
// ============================================================================

/// 卡片数据项
#[derive(Clone)]
pub enum CardItem {
    Album(AlbumCardItem),
    Artist(ArtistCardItem),
    LibraryFolder(LibraryFolderCardItem),
}

/// 专辑卡片数据
#[derive(Clone, PartialEq, Eq)]
pub struct AlbumCardItem {
    pub catalog: Option<lianyin_share::structs::query::CatalogObjectRef>,
    /// 用户可见的专辑名；路由身份使用 `album_name`。
    pub name: String,
    /// 用户可见的专辑艺术家；路由身份使用 `album_artist`。
    pub artist: String,
    pub album_name: String,
    pub album_artist: String,
    pub song_count: usize,
    pub cover_hash: String,
}

/// 艺术家卡片数据
#[derive(Clone)]
pub struct ArtistCardItem {
    pub catalog: Option<lianyin_share::structs::query::CatalogObjectRef>,
    /// 用户可见的艺术家名称；路由身份使用 `artist_name`。
    pub name: String,
    pub artist_name: String,
    pub song_count: usize,
    pub preview_album: Option<String>,
    pub avatar_cover_hash: String,
}

pub fn detail_route_for_card(item: &CardItem) -> (&'static str, PageArgs) {
    match item {
        CardItem::Album(album) => detail_route(
            DetailRouteTarget::Album {
                album_name: &album.album_name,
                album_artist: &album.album_artist,
            },
            album.catalog.as_ref(),
            item.cover_hash(),
        ),
        CardItem::Artist(artist) => detail_route(
            DetailRouteTarget::Artist {
                name: &artist.artist_name,
            },
            artist.catalog.as_ref(),
            item.cover_hash(),
        ),
        CardItem::LibraryFolder(folder) => {
            let params = library_detail_args(
                &lianyin_share::structs::library::LibraryMeta {
                    id: folder.library_id.clone(),
                    path: folder.path.clone(),
                    name: folder.name.clone(),
                    cover_hash: folder.cover_hash.clone(),
                },
                folder.remote_context.as_ref().map(|remote| remote.endpoint_id.as_str()),
            );
            (crate::router_setup::R_LIBRARY_DETAIL, params)
        }
    }
}

/// 远端封面补拉上下文：用于远端库目录封面的二级回退（本地 miss → 发起 P2P 拉取）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteCoverContext {
    pub endpoint_id: String,
    pub remote_library_id: String,
}

/// 库目录（子库/根库）卡片数据
#[derive(Clone, PartialEq, Eq)]
pub struct LibraryFolderCardItem {
    pub library_id: String,
    pub name: String,
    pub path: String,
    pub cover_hash: String,
    pub music_count: usize,
    pub children_count: usize,
    /// 远端补拉上下文：仅当本地 cover_hash 命中失败时，才会按此信息向源端发起拉取。
    pub remote_context: Option<RemoteCoverContext>,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PooledCardLayoutKind {
    Standard,
    LibraryFolder,
    CatalogAlbum,
    CatalogArtist,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PooledCardGridWidthStrategy {
    Default,
    MobileLockedTwoColumn,
}

impl CardItem {
    pub fn remote_detail_unavailable(&self) -> bool {
        let reference = match self {
            Self::Album(item) => item.catalog.as_ref(),
            Self::Artist(item) => item.catalog.as_ref(),
            _ => None,
        };
        reference.is_some_and(|reference| reference.scope.endpoint_id.is_some() && reference.object_id.is_empty())
    }

    pub fn name(&self) -> &str {
        match self {
            CardItem::Album(a) => &a.name,
            CardItem::Artist(a) => &a.name,
            CardItem::LibraryFolder(f) => &f.name,
        }
    }

    pub(crate) fn subtitle(&self, i18n: &crate::i18n::I18n) -> String {
        match self {
            Self::Album(album) => album.artist.clone(),
            Self::Artist(artist) => artist
                .preview_album
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("count", artist.song_count as i64);
                    i18n.t_args("music-index-track-count", &args)
                }),
            Self::LibraryFolder(_) => String::new(),
        }
    }

    pub fn cover_hash(&self) -> &str {
        match self {
            CardItem::Album(a) => &a.cover_hash,
            CardItem::Artist(a) => &a.avatar_cover_hash,
            CardItem::LibraryFolder(f) => &f.cover_hash,
        }
    }

    pub fn route(&self) -> (&'static str, PageArgs) {
        detail_route_for_card(self)
    }

    pub fn remote_cover_context(&self) -> Option<&RemoteCoverContext> {
        match self {
            CardItem::LibraryFolder(f) => f.remote_context.as_ref(),
            _ => None,
        }
    }
}

// ============================================================================
// 数据源
// ============================================================================

/// 网格实体持有的卡片数据，供扩池和重绑共用。
#[derive(Component, Default, Clone)]
pub struct LocalCardItems(pub Vec<CardItem>);

impl LocalCardItems {
    pub fn new(items: Vec<CardItem>) -> Self {
        Self(items)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&CardItem> {
        self.0.get(index)
    }
}

/// A continuation leaves all previous indices valid. The visible-range system
/// binds newly exposed indices and grows the pool if necessary.
pub(crate) fn append_card_items(world: &mut World, grid: Entity, items: Vec<CardItem>) -> Option<usize> {
    let inner = world
        .get::<Children>(grid)?
        .iter()
        .find(|&child| world.get::<PooledCardGridInner>(child).is_some())?;
    let count = world.get::<LocalCardItems>(grid)?.len() + items.len();
    let height = set_grid_count(world, grid, count)?;
    world.get_mut::<LocalCardItems>(grid)?.0.extend(items);
    set_inner_height(world, inner, height);
    Some(count)
}

fn set_grid_count(world: &mut World, grid: Entity, count: usize) -> Option<Val> {
    let mut config = world.get_mut::<PooledCardGrid>(grid)?;
    if config.layout_kind == PooledCardLayoutKind::LibraryFolder && count != config.total_count {
        // The number of occupied columns can change without a viewport resize.
        config.last_width = 0.0;
    }
    config.total_count = count;
    let height = card_grid_content_height(count, config.columns.max(1), &config.dims);
    Some(Val::Px(height))
}

fn set_inner_height(world: &mut World, entity: Entity, height: Val) {
    if let Some(mut node) = world.get_mut::<Node>(entity)
        && (node.height != height || node.min_height != height)
    {
        node.height = height;
        node.min_height = height;
    }
}

/// Replace one grid's items, preserving its layout state, binding and scroll owner.
pub(crate) fn replace_card_items(world: &mut World, grid: Entity, items: Vec<CardItem>) {
    let count = items.len();
    let Some(height) = set_grid_count(world, grid, count) else {
        return;
    };
    world.entity_mut(grid).insert(LocalCardItems::new(items));
    for entity in crate::ui::catalog_refresh::descendants(world, grid) {
        if world.get::<PooledCardGridInner>(entity).is_some() {
            set_inner_height(world, entity, height);
        }
        if let Some(index) = world.get::<PooledCardItem>(entity).and_then(|card| card.data_index) {
            // Retired absolute rows must not keep the old content extent alive after shrink.
            if index >= count
                && let Some(mut node) = world.get_mut::<Node>(entity)
            {
                node.top = Val::Px(0.0);
                node.left = Val::Px(0.0);
            }
            world
                .commands()
                .entity(entity)
                .insert(NeedCardRebind { target_index: index });
        }
    }
}

// ============================================================================
// 组件
// ============================================================================

/// 池化卡片网格配置
#[derive(Component)]
#[require(ui_widget::EnhancedScroll, LocalCardItems)]
pub struct PooledCardGrid {
    /// 总卡片数
    pub total_count: usize,
    /// 列数
    pub columns: usize,
    /// 缓冲行数
    pub buffer_rows: usize,
    /// 上次记录的容器宽度，用于检测 resize
    pub last_width: f32,
    /// 当前卡片尺寸
    pub dims: CardDimensions,
    /// 页面级宽度策略
    pub width_strategy: PooledCardGridWidthStrategy,
    /// 网格内容类型，用于在断点变化时选择对应的最小卡片尺寸。
    pub(crate) layout_kind: PooledCardLayoutKind,
}

/// 内容容器标记（用于 resize 时更新高度）
#[derive(Component)]
pub struct PooledCardGridInner;

/// 池化卡片项标记
#[derive(Component)]
pub struct PooledCardItem {
    pub data_index: Option<usize>,
}

/// 需要重新绑定数据的卡片
#[derive(Component)]
pub struct NeedCardRebind {
    pub target_index: usize,
}

/// 卡片数据组件（附在卡片实体上）
#[derive(Component, Clone)]
pub struct PooledCardData(pub CardItem);

#[derive(Component, Clone, Copy, Debug, Default)]
pub struct PooledCardClickPolicy {
    pub disabled: bool,
}

/// 卡片名称文本标记
#[derive(Component)]
pub struct PooledCardName;

/// 卡片副标题文本标记（艺术家名/统计等）
#[derive(Component)]
pub struct PooledCardSubtitle;

/// 库目录卡片歌曲数文本标记，用于池化重绑时同步统计。
#[derive(Component)]
pub(super) struct PooledLibraryFolderMusicCount;

/// 库目录卡片子文件夹数文本标记，用于池化重绑时同步统计。
#[derive(Component)]
pub(super) struct PooledLibraryFolderChildrenCount;

/// 库目录卡片可选子文件夹统计标记，用于池化重绑时切换显示。
#[derive(Component)]
pub(super) struct PooledLibraryFolderChildrenStats;

/// 卡片封面图标标记
#[derive(Component)]
pub struct PooledCardCover {
    pub cover_hash: String,
    pub entity: Entity,
    pub loaded: bool,
    /// 远端库目录封面补拉上下文；仅 `LibraryFolder` 卡片会在远端分支填充。
    pub remote_context: Option<RemoteCoverContext>,
}

/// Only recycled grid cards may hand their previous texture to the shared loader.
#[derive(Component, Default)]
struct RetiredCardCover(Option<super::cover_images::RetiredCover>);

/// 只读取已有封面缓存；缺失时不触发下载或文件补刮削。
#[derive(Component)]
pub(crate) struct CachedCardCoverOnly;

#[derive(Component)]
pub struct PooledCardCoverFallback;

/// 池需要扩展的标记 — 记录待分配的索引
#[derive(Component)]
pub(super) struct PoolDeficit(pub Vec<usize>);

// ============================================================================
// 异步封面加载
// ============================================================================

use super::cover_images::CoverLoadResult as CardCoverResult;

#[derive(Resource)]
pub struct CardCoverChannel {
    sender: Sender<CardCoverResult>,
    receiver: Receiver<CardCoverResult>,
    loading: HashSet<Entity>,
    /// 已发起远端拉取的 hash → 发起时间；超时后重试。
    remote_pending: std::collections::HashMap<String, std::time::Instant>,
}

impl Default for CardCoverChannel {
    fn default() -> Self {
        let (sender, receiver) = unbounded();
        Self {
            sender,
            receiver,
            loading: HashSet::new(),
            remote_pending: std::collections::HashMap::new(),
        }
    }
}

// ============================================================================
// 辅助函数
// ============================================================================

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn desktop_dims() -> CardDimensions {
        CARD_DIMS_DESKTOP
    }

    #[test]
    pub fn pooled_card_grid_external_refreshes_after_expand() {
        // 场景：external binding 下，滚动到中段后数据量从 30 扩展到 120，
        // 相同 scroll/viewport 参数应暴露更多可见索引（被 total_count clamp 解除）。
        let dims = desktop_dims();
        let columns = 4;
        let buffer_rows = 2;
        let scroll_top = 2000.0;
        let container_height = 600.0;

        let before = visible_card_range(scroll_top, container_height, columns, 30, buffer_rows, &dims);
        let after = visible_card_range(scroll_top, container_height, columns, 120, buffer_rows, &dims);

        assert!(before.end <= 30);
        assert!(
            after.end > before.end,
            "expanded total should yield a larger end index (before={:?}, after={:?})",
            before,
            after
        );
        assert!(after.end <= 120);
        assert!(after.start <= after.end);
    }

    #[test]
    pub fn pooled_card_grid_external_recomputes_on_geometry_change() {
        // 场景：外部 viewport 高度变化（例如 sticky header 收起 / 展开）时，
        // 同一 scroll_top 应解析出不同的可见区大小。
        let dims = desktop_dims();
        let columns = 4;
        let buffer_rows = 2;
        let total = 200;
        let scroll_top = 320.0;

        let small_range = visible_card_range(scroll_top, 400.0, columns, total, buffer_rows, &dims);
        let large_range = visible_card_range(scroll_top, 1200.0, columns, total, buffer_rows, &dims);

        assert!(
            large_range.end - large_range.start > small_range.end - small_range.start,
            "larger viewport must yield a larger visible range"
        );
        assert!(large_range.start <= small_range.start);
    }

    #[test]
    pub fn pooled_card_grid_self_owned_path_still_reuses_visible_range() {
        // 场景：SelfOwned 下，scroll_top 递增应单调推进可见区起点，
        // 并且相邻 scroll_top 的可见集合存在明显重叠（证明复用池化项不会撕裂）。
        let dims = desktop_dims();
        let columns = 5;
        let buffer_rows = 2;
        let total = 300;
        let container_height = 800.0;

        let range_a = visible_card_range(0.0, container_height, columns, total, buffer_rows, &dims);
        let row_stride = dims.height + dims.gap;
        let range_b = visible_card_range(row_stride, container_height, columns, total, buffer_rows, &dims);
        let range_c = visible_card_range(row_stride * 4.0, container_height, columns, total, buffer_rows, &dims);

        assert!(range_a.start <= range_b.start);
        assert!(range_b.start <= range_c.start);

        // A/B 之间应有大量重叠（只滚动一行）
        let a_set: std::collections::HashSet<_> = range_a.clone().collect();
        let b_set: std::collections::HashSet<_> = range_b.clone().collect();
        let overlap = a_set.intersection(&b_set).count();
        assert!(
            overlap >= (a_set.len().min(b_set.len()) / 2),
            "adjacent scroll positions must share the majority of visible indices"
        );
    }

    #[test]
    pub fn widget_lib_item_skips_cover_load_when_hash_empty() {
        // 空 cover_hash 绝不触发加载任务；非空才考虑下一步（本地磁盘 / 远端）。
        assert!(!should_attempt_cover_load(""));
        assert!(should_attempt_cover_load("abcd1234"));

        // LibraryFolderCardItem 保持 CardItem::cover_hash() 的传导一致性
        let empty_item = CardItem::LibraryFolder(LibraryFolderCardItem {
            library_id: "lib-empty".into(),
            name: "empty".into(),
            path: String::new(),
            cover_hash: String::new(),
            music_count: 0,
            children_count: 0,
            remote_context: None,
        });
        assert!(!should_attempt_cover_load(empty_item.cover_hash()));

        let filled_item = CardItem::LibraryFolder(LibraryFolderCardItem {
            library_id: "lib-filled".into(),
            name: "filled".into(),
            path: String::new(),
            cover_hash: "deadbeef".into(),
            music_count: 3,
            children_count: 1,
            remote_context: None,
        });
        assert!(should_attempt_cover_load(filled_item.cover_hash()));
    }

    #[test]
    pub fn library_folder_card_requests_remote_cover_only_with_source() {
        // 有 cover_hash + 远端来源 → 会向远端发起补拉。
        let with_remote = LibraryFolderCardItem {
            library_id: "lib-remote".into(),
            name: "remote".into(),
            path: String::new(),
            cover_hash: "abcd1234".into(),
            music_count: 12,
            children_count: 2,
            remote_context: Some(RemoteCoverContext {
                endpoint_id: "peer-1".into(),
                remote_library_id: "origin-99".into(),
            }),
        };
        assert!(card_item_requests_remote_cover(
            &with_remote.cover_hash,
            with_remote.remote_context.as_ref(),
        ));

        // 本地库（无来源）即使 cover_hash 非空也不会触发远端请求。
        let local_only = LibraryFolderCardItem {
            library_id: "lib-local".into(),
            name: "local".into(),
            path: String::new(),
            cover_hash: "abcd1234".into(),
            music_count: 7,
            children_count: 0,
            remote_context: None,
        };
        assert!(!card_item_requests_remote_cover(
            &local_only.cover_hash,
            local_only.remote_context.as_ref(),
        ));

        // 空 cover_hash 即使带 source 也必须跳过（空 hash = 无封面）。
        let empty_with_source = LibraryFolderCardItem {
            library_id: "lib-empty-src".into(),
            name: "empty".into(),
            path: String::new(),
            cover_hash: String::new(),
            music_count: 0,
            children_count: 0,
            remote_context: Some(RemoteCoverContext {
                endpoint_id: "peer-2".into(),
                remote_library_id: "origin-0".into(),
            }),
        };
        assert!(!card_item_requests_remote_cover(
            &empty_with_source.cover_hash,
            empty_with_source.remote_context.as_ref(),
        ));
    }
}

#[derive(Component)]
pub(super) struct RemoteFolderDetails;

#[derive(Component)]
pub(super) struct LocalFolderChevron;
