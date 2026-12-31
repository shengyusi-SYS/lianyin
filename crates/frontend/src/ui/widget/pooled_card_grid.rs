//! 目录和搜索共用卡片。按实际内容宽度分行，滚动、行复用和交互回收由 PooledList 负责。

#[cfg(test)]
mod artist_cover_tests;
mod card_builder;
mod cover_tasks;
mod systems;
mod update;

use super::missing_covers::CoverRetry;
use crate::router_setup::*;
use bevy::prelude::*;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::HashSet;

use crate::ui::catalog_source::{DetailRouteTarget, detail_route};

pub(crate) use cover_tasks::centered_square_rect;
pub use cover_tasks::{card_item_requests_remote_cover, should_attempt_cover_load};
pub(crate) use update::sync_grid_layout;

fn install_grid_rows(app: &mut App) {
    app.add_systems(PostUpdate, sync_grid_layout.after(bevy::ui::UiSystems::Layout))
        .add_systems(
            Update,
            (update::bind_grid_rows, systems::project_cards)
                .chain()
                .in_set(ui_widget::PooledListSystems::Bind),
        );
}

pub struct PooledCardGridPlugin;
impl Plugin for PooledCardGridPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<super::cover_images::CoverImagesPlugin>() {
            app.add_plugins(super::cover_images::CoverImagesPlugin);
        }
        install_grid_rows(app);
        app.init_resource::<CardCoverChannel>()
            .add_systems(
                Update,
                cover_tasks::handle_card_cover_results.after(systems::project_cards),
            )
            .add_observer(cover_tasks::on_cover_settled)
            .add_systems(
                PostUpdate,
                (cover_tasks::request_catalog_covers, cover_tasks::spawn_card_cover_tasks)
                    .after(bevy::ui::UiSystems::Clipping)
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
#[derive(Clone, PartialEq, Eq)]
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
#[derive(Clone, PartialEq, Eq)]
pub struct ArtistCardItem {
    pub catalog: Option<lianyin_share::structs::query::CatalogObjectRef>,
    /// 用户可见的艺术家名称；路由身份使用 `artist_name`。
    pub name: String,
    pub artist_name: String,
    pub song_count: usize,
    pub preview_album: Option<String>,
    pub avatar_cover_hash: String,
}

impl AlbumCardItem {
    pub(crate) fn route(&self) -> (&'static str, PageArgs) {
        detail_route(
            DetailRouteTarget::Album {
                album_name: &self.album_name,
                album_artist: &self.album_artist,
            },
            self.catalog.as_ref(),
            &self.cover_hash,
        )
    }
}

impl ArtistCardItem {
    pub(crate) fn route(&self) -> (&'static str, PageArgs) {
        detail_route(
            DetailRouteTarget::Artist {
                name: &self.artist_name,
            },
            self.catalog.as_ref(),
            &self.avatar_cover_hash,
        )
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

impl CardItem {
    /// 跟随详情路由的身份规则。有目录 ID 时，显示名和封面都可独立更新。
    fn same_target(&self, next: &Self) -> bool {
        let (old_ref, new_ref, same_name) = match (self, next) {
            (Self::Album(a), Self::Album(b)) => (
                &a.catalog,
                &b.catalog,
                a.album_name == b.album_name && a.album_artist == b.album_artist,
            ),
            (Self::Artist(a), Self::Artist(b)) => (&a.catalog, &b.catalog, a.artist_name == b.artist_name),
            (Self::LibraryFolder(a), Self::LibraryFolder(b)) => {
                return a.library_id == b.library_id && a.remote_context == b.remote_context;
            }
            _ => return false,
        };
        old_ref == new_ref && (same_name || old_ref.as_ref().is_some_and(|r| !r.object_id.is_empty()))
    }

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
        match self {
            Self::Album(album) => album.route(),
            Self::Artist(artist) => artist.route(),
            Self::LibraryFolder(folder) => {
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
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn get(&self, index: usize) -> Option<&CardItem> {
        self.0.get(index)
    }
}

/// 追加不改变已有卡片身份。尾行未填满时，即使行数相同也要绑定新列。
pub(crate) fn append_card_items(world: &mut World, grid: Entity, items: Vec<CardItem>) -> Option<usize> {
    let mut current = world.get_mut::<LocalCardItems>(grid)?;
    if items.is_empty() {
        return Some(current.len());
    }
    current.0.extend(items);
    let count = current.len();
    sync_row_count(world, grid, count);
    Some(count)
}

pub(crate) fn replace_card_items(world: &mut World, grid: Entity, items: Vec<CardItem>) {
    let mut visible = world
        .get::<PooledCardGrid>(grid)
        .zip(world.get::<ui_widget::PooledListState>(grid))
        .map(|(layout, rows)| layout.visible_cards(rows))
        .unwrap_or_default();
    let Some(mut current) = world.get_mut::<LocalCardItems>(grid) else {
        return;
    };
    if current.0 == items {
        return;
    }
    // 只检查行池持有的卡片是否需要重绑。屏外数据在滚入时自然绑定。
    let count = items.len();
    let mut rebind = current.len() != count;
    let invalidate = visible.any(|index| match (current.get(index), items.get(index)) {
        (Some(old), Some(new)) if old != new => {
            rebind = true;
            !old.same_target(new)
        }
        (Some(_), None) => true,
        _ => false,
    });
    current.0 = items;
    if rebind {
        sync_row_count(world, grid, count);
    }
    if invalidate {
        world.entity_mut(grid).insert(ui_widget::PooledListInvalidated);
    }
}

/// 已测量的目录在交付新数据时同步行数，让当帧布局和路由恢复读取同一份内容高度。
fn sync_row_count(world: &mut World, grid: Entity, count: usize) {
    if let Some(layout) = world.get::<PooledCardGrid>(grid)
        && layout.columns > 0
    {
        let rows = count.div_ceil(layout.columns);
        if let Some(mut list) = world.get_mut::<ui_widget::PooledList>(grid) {
            // 同行数也要标记配置变更，让行池更新可见内容，保留交互状态。
            list.total_count = rows;
        }
    }
}

#[derive(Component, Default, PartialEq)]
pub(crate) struct PooledCardGrid {
    columns: usize,
    column_gap: f32,
    shape: card_builder::CardShape,
}

impl PooledCardGrid {
    pub(crate) fn catalog(items: Vec<CardItem>, inner_name: String) -> impl Bundle {
        (
            Self::rows(items, inner_name, ui_widget::PooledListBinding::SelfOwned),
            ui_widget::EnhancedScroll,
        )
    }

    pub(crate) fn folders(items: Vec<CardItem>, owner: Entity) -> impl Bundle {
        Self::rows(
            items,
            "library_detail_folders_inner".into(),
            ui_widget::PooledListBinding::External {
                scroll_owner: owner,
                viewport_owner: owner,
            },
        )
    }

    fn rows(items: Vec<CardItem>, name: String, binding: ui_widget::PooledListBinding) -> impl Bundle {
        // 不预估窗口尺寸。首次布局后再交给行池分配可见内容。
        let mut list = ui_widget::PooledListBundle::new(0, 1.0, 0.0);
        list.binding = binding;
        list.config.buffer_count = 2;
        (
            Self::default(),
            LocalCardItems(items),
            list,
            children![(
                Name::new(name),
                ui_widget::PooledListContent,
                Node {
                    width: percent(100.0),
                    flex_shrink: 0.0,
                    ..default()
                }
            )],
        )
    }

    pub(crate) fn visible_cards(&self, rows: &ui_widget::PooledListState) -> std::ops::Range<usize> {
        rows.visible_range.start * self.columns..rows.visible_range.end * self.columns
    }
}

#[derive(Component)]
pub(crate) struct PooledCardItem {
    pub data_index: usize,
    shape: card_builder::CardShape,
    art: Entity,
}

#[derive(Component, Clone)]
#[require(CoverRetry)]
pub struct PooledCardData(pub CardItem);

#[derive(Component)]
enum CardText {
    Name,
    Subtitle,
    MusicCount,
    ChildrenCount,
}

#[derive(Component)]
pub(super) struct PooledLibraryFolderChildrenStats;

/// 卡片封面图标标记
#[derive(Component, Default)]
pub struct PooledCardCover {
    pub(crate) cover_hash: String,
    pub(crate) loaded: bool,
    pub(crate) remote_context: Option<RemoteCoverContext>,
    retry: CoverRetry,
}

impl PooledCardCover {
    pub(crate) fn new(hash: String, remote_context: Option<RemoteCoverContext>) -> Self {
        Self {
            loaded: hash.is_empty(),
            cover_hash: hash,
            remote_context,
            retry: default(),
        }
    }

    /// 已安装的图片可以跨来源复用，未完成的请求和重试次数只属于原绑定。
    pub(crate) fn rebind(&mut self, hash: &str, remote: Option<&RemoteCoverContext>, installed: bool) -> bool {
        let changed = self.cover_hash != hash;
        if changed || self.remote_context.as_ref() != remote {
            self.cover_hash = hash.to_owned();
            self.remote_context = remote.cloned();
            self.retry = default();
            self.loaded = hash.is_empty() || (!changed && installed);
        }
        changed
    }
}

/// Only recycled grid cards may hand their previous texture to the shared loader.
#[derive(Component, Default)]
struct RetiredCardCover(Option<super::cover_images::RetiredCover>);

/// 只读取已有封面缓存；缺失时不触发下载或文件补刮削。
#[derive(Component)]
pub(crate) struct CachedCardCoverOnly;

#[derive(Component)]
pub struct PooledCardCoverFallback;

use super::cover_images::CoverLoadResult as CardCoverResult;

#[derive(Resource)]
pub struct CardCoverChannel {
    sender: Sender<CardCoverResult>,
    receiver: Receiver<CardCoverResult>,
    loading: HashSet<Entity>,
}

impl Default for CardCoverChannel {
    fn default() -> Self {
        let (sender, receiver) = unbounded();
        Self {
            sender,
            receiver,
            loading: HashSet::new(),
        }
    }
}

// ============================================================================
// 辅助函数
// ============================================================================

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    // T2：用真实行池和卡片投影承接页面查询回执，只给无渲染器的用例补上视口尺寸。
    pub(crate) fn mount_grid_rows(app: &mut App) {
        app.add_plugins(ui_widget::PooledListPlugin);
        install_grid_rows(app);
    }

    pub(crate) fn settle_grid(app: &mut App) {
        let world = app.world_mut();
        for mut node in world
            .query_filtered::<&mut ComputedNode, With<PooledCardGrid>>()
            .iter_mut(world)
        {
            if node.size == Vec2::ZERO {
                node.size = Vec2::new(736., 480.);
                node.inverse_scale_factor = 1.;
            }
        }
        app.update();
        app.update();
    }

    #[test]
    fn widget_lib_item_skips_cover_load_when_hash_empty() {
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
    fn library_folder_card_requests_remote_cover_only_with_source() {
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
