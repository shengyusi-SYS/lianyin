//! # 池化音乐列表组件
//!
//! 基于 `pooled_list` 通用虚拟滚动引擎，专门用于展示音乐列表。
//!
//! ## 架构
//!
//! - `bevy_ui_virtual_list`（经 ui_widget 重导出）负责占位、槽位和可见范围
//! - 本模块负责音乐数据绑定、UI 内容更新、异步封面加载
//!
//! ## 使用方式
//!
//! 1. 将音乐数据作为 `MusicListDataSource` 组件绑定到页面 owner
//! 2. 添加列表和 `PooledMusicListContent`；库按实际视口创建槽位
//! 3. 本模块在 Build/Bind 阶段构建音乐内容并处理 `NeedRebind`
//! 4. 点击音乐项触发播放（On<TapActivate>，自动过滤拖拽）
//!
//! ## 性能优化
//!
//! - 异步实时加载：封面在后台线程解码，通过 channel 返回结果
//! - 封面按 hash 更新：文字重绑定复用当前图片，不重复解码相同封面
//! - 每帧限制：每帧最多启动 5 个加载任务，处理 10 个结果
//! - 首次加载：封面槽独立占位，加载器直接查询实际 Entity，不等待行重绑

#[cfg(test)]
use crate::router_setup::R_HOME;
use bevy::{
    ecs::{system::SystemParam, world::CommandQueue},
    prelude::*,
    ui::widget::ImageNode,
    ui_widgets::Button,
    window::RequestRedraw,
};
use bevy_flair::prelude::*;
use crossbeam_channel::{Receiver, Sender, unbounded};
use lianyin_share::structs::{
    invoke::{
        CompleteSourceDescriptor, EnsureCoversInvoke, FetchRemoteCoversInvoke, InvokeSenderTrait, LianYinInvoke,
        LibraryPlayScope, PlaySourceContext, PlaylistTrackEntry, QueueSourceDescriptor, RemotePlayContext,
        RemovePlaylistTrackInvoke, RequestScrapeInvoke, SourceSortDescriptor,
    },
    music::{Music, MusicId, MusicListEntryId, MusicMeta},
    music_list::{MusicListId, SortField, SortOrder},
};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::router_setup::*;
#[cfg(test)]
use crate::ui::widget::music_item_menu::MusicItemMenuTarget;
use crate::{
    ResourceClientCtx,
    plugin::{
        AsyncTask,
        svg_icon::SvgIconsArc,
        ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst_now},
    },
};
use crate::{
    router_setup::{
        R_ALBUM_DETAIL, R_ARTIST_DETAIL, R_COLLECTED, R_LIBRARY_DETAIL, R_MUSICLIST_DETAIL, R_PLAYLIST_DETAIL,
        R_PLAYLISTS, R_SONGS, ResLibraryDetailContext,
    },
    ui::{
        player_state_cache::PlayerStateCache,
        ui_event::{MusicMetadataUpdated, RemoteCoversDownloaded},
        view::{
            library_detail::LibraryDetailCurrentSort,
            playlist::{
                PlaylistCurrentSort, PlaylistDragState, PlaylistPageSourceContext, PlaylistTrackRemovedLocally,
                QueueWindowState, playlist_membership_edit_disabled, playlist_queue_edit_allowed,
            },
            songs::SongsCurrentSort,
        },
        widget::control_bar::{CurrentPlayingPlaylistEntry, CurrentPlayingTrack},
        widget::music_item_menu::{MusicItemMenuButton, MusicItemRemoveTarget, RemoveMusicItemRequested},
    },
};
use ui_widget::{
    NeedRebind, PooledListItem, TapActivate, ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, UiUpdateDemand,
    tokens,
};

#[cfg(test)]
mod cover_tests;
mod queue_cover;
mod queue_feedback;
mod remote_cover;

use remote_cover::RemoteSongCovers;
pub(crate) use remote_cover::{RequestRemoteSongCover, SongCoverSettled};

// ============================================================================
// 样式常量
// ============================================================================

/// 列表项固定高度（像素）
pub const MUSIC_ITEM_HEIGHT: f32 = 60.0;

/// 列表项默认间距（像素）
pub const MUSIC_ITEM_GAP: f32 = 2.0;

/// Catalog and queue rows share content. Their list owns the row height and spacing.
pub(crate) const CATALOG_MUSIC_ITEM_HEIGHT: f32 = 58.0;
pub(crate) const CATALOG_MUSIC_ITEM_GAP: f32 = MUSIC_ITEM_GAP;

// ============================================================================
// 刮削优先级请求去抖
// ============================================================================

/// 收集可见区域中未刮削歌曲的 ID，按来源去抖后批量发送 request_scrape。
#[derive(Resource)]
struct PendingScrapeRequest {
    by_endpoint: HashMap<Option<String>, Vec<MusicId>>,
    last_scroll_time: Instant,
}

impl Default for PendingScrapeRequest {
    fn default() -> Self {
        Self {
            by_endpoint: HashMap::new(),
            last_scroll_time: Instant::now(),
        }
    }
}

// ============================================================================
// 插件
// ============================================================================

/// 池化音乐列表插件
///
/// 注册以下功能：
/// - `pooled_music_rebind_system`：响应 `NeedRebind`，更新列表项的文本和封面状态
/// - `spawn_cover_load_tasks`：每帧检查未加载的封面，在后台线程异步解码
/// - `handle_cover_load_results`：接收后台线程的解码结果，更新 `ImageNode`
/// - `on_music_item_click`：处理音乐项点击（播放）
pub struct PooledMusicListPlugin;
impl Plugin for PooledMusicListPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<super::cover_images::CoverImagesPlugin>() {
            app.add_plugins(super::cover_images::CoverImagesPlugin);
        }
        app.init_resource::<CoverLoadChannel>()
            .init_resource::<PendingScrapeRequest>()
            .init_resource::<UiUpdateDemand>()
            .add_systems(
                Update,
                (
                    (
                        sync_music_list_projection
                            .in_set(MusicListPresentation)
                            .before(ui_widget::PooledListRangeUpdate),
                        build_music_pool.in_set(ui_widget::PooledListSystems::Build),
                        pooled_music_rebind_system.in_set(ui_widget::PooledListSystems::Bind),
                    )
                        .chain(),
                    handle_cover_load_results,
                    sync_live_provider_names.before(ui_widget::PooledListSystems::Bind),
                    update_playing_highlight,
                    (
                        queue_feedback::sync,
                        (sync_queue_caption_layout, sync_music_action_bar_display),
                    )
                        .chain()
                        .after(ui_widget::PooledListSystems::Bind),
                    flush_pending_scrapes.after(ui_widget::PooledListSystems::Bind),
                ),
            )
            .add_systems(
                PostUpdate,
                spawn_cover_load_tasks
                    .after(bevy::ui::UiSystems::Clipping)
                    .after(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
            )
            .add_observer(on_music_item_remove_requested)
            .add_observer(on_music_item_click)
            .add_observer(on_music_metadata_updated)
            .add_observer(on_remote_covers_downloaded)
            .add_observer(remote_cover::request_remote_song_cover)
            .add_observer(remote_cover::install_remote_song_cover);
        info!("PooledMusicListPlugin initialized");
    }
}

// ============================================================================
// 组件定义
// ============================================================================

/// 音乐列表项数据组件
///
/// 附加在每个池化列表项的根实体上，存储当前绑定的音乐元数据。
/// 用于点击事件处理时获取对应的音乐数据。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaylistTrackBinding {
    pub(crate) live_source: Option<lianyin_share::structs::invoke::QueueLiveSource>,
    pub playlist_id: MusicListId,
    pub entry_id: MusicListEntryId,
    pub music_id: MusicId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MusiclistTrackBinding {
    pub musiclist_id: MusicListId,
    pub entry_id: MusicListEntryId,
    pub music_id: MusicId,
    pub allow_move: bool,
    pub allow_remove: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MusicListItem {
    pub music: MusicMeta,
    pub playlist_track: Option<PlaylistTrackBinding>,
    pub musiclist_track: Option<MusiclistTrackBinding>,
    pub(crate) unmaterialized_remote: bool,
    pub(crate) remote_music_endpoint: Option<String>,
}

impl MusicListItem {
    pub(crate) fn live_source(&self) -> Option<&lianyin_share::structs::invoke::QueueLiveSource> {
        self.playlist_track.as_ref()?.live_source.as_ref()
    }

    pub(crate) fn from_playlist_track(playlist_id: &str, entry: PlaylistTrackEntry) -> Self {
        Self {
            music: entry.music,
            playlist_track: Some(PlaylistTrackBinding {
                live_source: entry.live_source,
                playlist_id: playlist_id.to_owned(),
                entry_id: entry.entry_id,
                music_id: entry.music_id,
            }),
            ..Default::default()
        }
    }

    /// Entry operations retain their target even when catalog display redirects.
    pub(crate) fn reference_music_id(&self) -> &MusicId {
        self.playlist_track
            .as_ref()
            .map(|track| &track.music_id)
            .or_else(|| self.musiclist_track.as_ref().map(|track| &track.music_id))
            .unwrap_or(&self.music.id)
    }
}

#[derive(Component, Clone)]
pub struct PooledMusicData(pub MusicListItem);

/// Creation-time catalog variant, copied from the pool content to each built slot.
/// Runtime text, selection and covers remain owned by the existing rebind systems.
#[derive(Component, Clone, Copy, Default)]
pub(crate) struct CatalogMusicList {
    pub hide_album: bool,
}

/// 音乐行的挂载容器，以及补建行需要沿用的页面拖拽上下文。
#[derive(Component, Default)]
#[require(ui_widget::PooledListContent)]
pub(crate) struct PooledMusicListContent {
    pub playlist_drag: Option<crate::ui::view::playlist::PlaylistDragVisualRow>,
    pub musiclist_drag: Option<crate::ui::view::musiclist::MusiclistDragVisualRow>,
    pub catalog: Option<CatalogMusicList>,
    /// Bounded panels only show the combined caption, even on a wide desktop.
    pub compact: bool,
}

fn build_music_pool(
    mut commands: Commands,
    mut rows: Query<(Entity, &ui_widget::PooledListOwner, &PooledListItem, &mut Node), With<ui_widget::NeedBuild>>,
    contents: Query<&PooledMusicListContent>,
    children: Query<&Children>,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    sources: MusicListSources,
    i18n: Res<crate::i18n::I18n>,
    discovery: Option<Res<crate::emit_handler::FrontendNetworkRefreshState>>,
) {
    for (row, owner, binding, mut node) in &mut rows {
        let Some(index) = binding.data_index else { continue };
        let Some(source_owner) = sources.owner(owner.0) else {
            continue;
        };
        let Some(content) = children
            .get(owner.0)
            .ok()
            .and_then(|children| children.iter().find(|entity| contents.contains(*entity)))
        else {
            continue;
        };
        let Ok(context) = contents.get(content) else { continue };
        let placeholder;
        let item = match sources.display_item(source_owner, index) {
            Some(item) => item,
            None => {
                placeholder = MusicListItem::default();
                &placeholder
            }
        };
        let live = queue_live_label(item, discovery.as_deref().and_then(|state| state.clients()), &i18n);
        node.border_radius = BorderRadius::all(Val::Px(12.0));
        let feedback = sources.search_feedback(row, &item.music);
        let mut row = commands.entity(row);
        row.insert(music_item_content_for_layout(
            index,
            item,
            &icons.icons,
            context,
            (i18n.t("player-more"), i18n.t("player-queue-move")),
            live,
            feedback,
        ));
        if let Some(catalog) = context.catalog {
            row.insert(catalog);
        }
        let mut classes = ClassList::new("ordinary-catalog-track");
        if feedback.is_some() {
            classes.add("has-feedback");
        }
        row.insert((classes, bevy::input_focus::tab_navigation::TabIndex(0)));
        row.remove::<ui_widget::NeedBuild>();
        if let Some(drag) = &context.playlist_drag {
            row.insert(drag.clone());
        }
        if let Some(drag) = &context.musiclist_drag {
            row.insert(drag.clone());
        }
    }
}

/// 标记音乐项的标题文本节点
#[derive(Component, Clone)]
struct PooledMusicTitle;

/// 标记音乐项的来源文本节点
#[derive(Component, Clone)]
struct PooledMusicSource;

#[derive(Component, Clone, Copy)]
pub(crate) struct TrackColumn(pub SortField);

#[derive(Component)]
enum Credit {
    Artist,
    Album,
}

impl Credit {
    fn value(&self, music: &MusicMeta, live: Option<&LiveQueueLabel>, hide_album: bool) -> String {
        match self {
            Self::Artist => live.map_or_else(|| music_artist(music), |live| live.provider.clone()),
            Self::Album if live.is_none() && !hide_album => music.album.clone(),
            Self::Album => String::new(),
        }
    }
}

/// Sortable catalog header with the same column proportions as its virtual rows.
pub(crate) fn track_columns(i18n: &crate::i18n::I18n) -> impl Bundle + use<> {
    use ui_widget::design_system::{self as ds, ButtonKind};
    let cells = [
        (SortField::Title, "library-detail-tracks", "track-column-title"),
        (SortField::Artist, "music-detail-artist", "track-column-artist"),
        (SortField::Album, "music-detail-album", "track-column-album"),
        (SortField::Duration, "music-detail-duration", "track-column-time"),
    ]
    .map(|(field, key, class)| (field, i18n.t(key), class));
    (
        Name::new("track-columns"),
        ClassList::new("track-columns"),
        Node::default(),
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            for (field, text, class) in cells {
                let mut col = parent.spawn((Node::default(), ClassList::new(class)));
                let label = (
                    Text::new(text),
                    TextLayout::no_wrap(),
                    ThemeTextColor(tokens::TEXT_MUTED),
                    ui_widget::ui_text_font(13.),
                    Pickable::IGNORE,
                );
                col.with_child((
                    ds::button_root(ButtonKind::Ghost),
                    TrackColumn(field),
                    Node::default(),
                    children![label],
                ));
            }
        })),
    )
}

#[derive(Component, Clone)]
struct QueueCaption(bool);

/// 标记音乐项的时长文本节点
#[derive(Component, Clone)]
struct PooledMusicDuration;

#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PooledPlaylistDragHandle {
    pub playlist_id: Option<MusicListId>,
    pub entry_id: Option<MusicListEntryId>,
    pub data_index: usize,
}

#[derive(Component)]
struct PooledPlaylistDragHandleSlot;

#[derive(Component)]
struct PooledMusicMenuActionSlot;

#[derive(Component, Clone, Copy)]
struct QueueLiveGlyph;

#[derive(Component)]
struct PooledMusicActionsBar;

/// 标记音乐项的封面容器节点
///
/// 封面加载流程：
/// 槽位尺寸独立于图片资产；加载器直接查询实际 Entity，首次加载不等待行重绑。
/// `handle_cover_load_results` 按 Entity/hash 核验结果，再更新 `ImageNode`。
#[derive(Component)]
struct PooledMusicCover {
    music_id: MusicId,
    /// 封面 hash（空字符串表示无封面）
    cover_hash: String,
    load: CoverLoad,
    /// At most one no-longer-displayed image, transferred to the next decode.
    retired: Option<super::cover_images::RetiredCover>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CoverLoad {
    #[default]
    Local,
    // A missing queue cover is only requested while its slot stays in view.
    ZoneMiss(Option<Instant>),
    Settled,
}

impl PooledMusicCover {
    fn retire_image(&mut self, node: &mut ImageNode) {
        if let Some(retired) = super::cover_images::RetiredCover::take_from(&self.cover_hash, &mut node.image) {
            self.retired = Some(retired);
            node.rect = None;
        }
    }
}

// ============================================================================
// 页面所属数据源
// ============================================================================

/// 远端浏览上下文
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteContext {
    pub endpoint_id: String,
    pub library_id: String,
}

/// 音乐列表数据源
///
/// 存在实际页面 owner 上；列表、行及页头动作读取同一份所属数据。
/// Optional local presentation input. Canonical queue entries remain in the source.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MusicListPresentation;

#[derive(Component, Default, Clone)]
pub(crate) struct MusicListFilter {
    pub(crate) query: String,
}

#[derive(Component, Default)]
pub(crate) struct MusicListProjection {
    // The ordinary queue is already in display order. A filter keeps only
    // its matching source offsets, in ascending order.
    indices: Option<Vec<usize>>,
    identities: Vec<ProjectedMusicIdentity>,
}

// Metadata has its own targeted row delivery. Only changes to the displayed
// index/entry mapping require the virtual list to release and rebind all slots.
#[derive(PartialEq, Eq)]
struct ProjectedMusicIdentity {
    music_id: MusicId,
    playlist_track: Option<PlaylistTrackBinding>,
    musiclist_track: Option<MusiclistTrackBinding>,
}

impl ProjectedMusicIdentity {
    fn from_item(item: &MusicListItem) -> Self {
        Self {
            music_id: item.reference_music_id().clone(),
            playlist_track: item.playlist_track.clone(),
            musiclist_track: item.musiclist_track.clone(),
        }
    }

    fn matches(&self, item: &MusicListItem) -> bool {
        &self.music_id == item.reference_music_id()
            && self.playlist_track == item.playlist_track
            && self.musiclist_track == item.musiclist_track
    }
}

impl MusicListProjection {
    pub(crate) fn visible_index(&self, canonical: usize) -> Option<usize> {
        match &self.indices {
            Some(indices) => indices.binary_search(&canonical).ok(),
            None => (canonical < self.identities.len()).then_some(canonical),
        }
    }

    fn source_index(&self, slot: usize) -> Option<usize> {
        match &self.indices {
            Some(indices) => indices.get(slot).copied(),
            None => (slot < self.identities.len()).then_some(slot),
        }
    }
}

/// Only transliterate an ASCII query, after checking the actual metadata.
/// Reuse the two buffers across every row and field of a single filter pass.
#[derive(Default)]
pub(crate) struct TrackMatcher {
    query: String,
    syllables: String,
    initials: String,
}

impl TrackMatcher {
    pub(crate) fn new(query: &str) -> Self {
        Self {
            query: query.trim().to_lowercase(),
            ..default()
        }
    }

    pub(crate) fn matches(&mut self, music: &MusicMeta) -> bool {
        if self.query.is_empty() {
            return true;
        }
        let title = if music.title.trim().is_empty() {
            &music.file_name
        } else {
            &music.title
        };
        // Credits, the legacy artist and the artists array often contain
        // the same spelling. Transliterate identical credits only once.
        let credit = &music.artist_credit.display;
        self.matches_field(title)
            || self.matches_field(credit)
            || (&music.artist != credit && self.matches_field(&music.artist))
            || self.matches_field(&music.album)
            || music
                .artists
                .iter()
                .any(|artist| artist != credit && artist != &music.artist && self.matches_field(artist))
    }
    fn matches_field(&mut self, value: &str) -> bool {
        use pinyin::ToPinyin;
        if value.is_empty() {
            return false;
        }
        if value.is_ascii() {
            if !self.query.is_ascii() {
                return false;
            }
            value.clone_into(&mut self.syllables);
            self.syllables.make_ascii_lowercase();
            return self.syllables.contains(&self.query);
        }
        if value.to_lowercase().contains(&self.query) {
            return true;
        }
        if !self.query.is_ascii() {
            return false;
        }
        self.syllables.clear();
        self.initials.clear();
        for ch in value.chars() {
            if let Some(py) = ch.to_pinyin() {
                self.syllables.push_str(py.plain());
                self.initials.push(py.plain().as_bytes()[0] as char);
            } else if ch.is_ascii_alphanumeric() {
                self.syllables.push(ch.to_ascii_lowercase());
                self.initials.push(ch.to_ascii_lowercase());
            }
        }
        self.syllables.contains(&self.query) || self.initials.contains(&self.query)
    }
}

pub(crate) fn sync_music_list_projection(
    mut commands: Commands,
    sources: Query<(
        Entity,
        Ref<MusicListDataSource>,
        Ref<MusicListFilter>,
        Option<&MusicListProjection>,
    )>,
    parents: Query<&ChildOf>,
    mut lists: Query<(
        Entity,
        &mut ui_widget::PooledList,
        &mut ScrollPosition,
        Option<&ComputedNode>,
    )>,
) {
    for (owner, source, filter, previous) in &sources {
        if !source.is_changed() && !filter.is_changed() && previous.is_some() {
            continue;
        }
        let mut matcher = TrackMatcher::new(&filter.query);
        let indices = (!matcher.query.is_empty())
            .then(|| {
                source
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(index, item)| matcher.matches(&item.music).then_some(index))
                    .collect::<Vec<_>>()
            })
            .filter(|map| map.len() != source.items.len());
        let count = indices.as_ref().map_or(source.items.len(), Vec::len);
        let item = |slot: usize| &source.items[indices.as_ref().map_or(slot, |map| map[slot])];
        let mapping_changed = previous.is_none_or(|previous| {
            previous.indices != indices
                || previous.identities.len() != count
                || previous
                    .identities
                    .iter()
                    .enumerate()
                    .any(|(slot, identity)| !identity.matches(item(slot)))
        });
        for (list, mut config, mut scroll, computed) in &mut lists {
            if list != owner && !parents.iter_ancestors::<ChildOf>(list).any(|parent| parent == owner) {
                continue;
            }
            if config.total_count != count {
                config.total_count = count;
            }
            if filter.is_changed() && scroll.y != 0.0 {
                scroll.y = 0.0;
            } else if let Some(computed) = computed {
                let height = ui_widget::calculate_content_height(count, config.item_height, config.gap);
                let next = scroll
                    .y
                    .min((height - computed.content_box().height() * computed.inverse_scale_factor()).max(0.0));
                if scroll.y != next {
                    scroll.y = next;
                }
            }
            if mapping_changed {
                commands.entity(list).insert(ui_widget::PooledListInvalidated);
            }
        }
        if mapping_changed {
            let identities = (0..count)
                .map(|slot| ProjectedMusicIdentity::from_item(item(slot)))
                .collect();
            commands
                .entity(owner)
                .insert(MusicListProjection { indices, identities });
        }
    }
}

#[derive(Component, Default, Clone, PartialEq)]
#[require(RemoteSongCovers)]
pub struct MusicListDataSource {
    pub(crate) zone_queue: Option<lianyin_share::structs::zone_control::ZoneQueueRef>,
    /// Queue entry to remind visually; never a playback command or projection.
    pub(crate) remembered_entry: Option<MusicListEntryId>,
    /// 音乐元数据列表
    pub items: Vec<MusicListItem>,
    /// 当前来源范围的总数；0 表示未提供
    pub total_count: usize,
    /// 目录只布局已加载前缀；其他来源保留原占位合同。
    pub(crate) layout_loaded_only: bool,
    /// 是否已全部加载
    pub fully_loaded: bool,
    /// 未物化远端结果的封面来源端点；只用于封面补拉，不触发元数据刮削。
    pub(crate) cover_endpoint_id: Option<String>,
    /// 远端浏览上下文（本地源为 None）
    pub remote_context: Option<RemoteContext>,
}

/// Use the existing hierarchy only when a pointer, action or cover needs a row.
/// The slot owns the current binding, including after recycling.
#[derive(SystemParam)]
pub(crate) struct MusicRows<'w, 's> {
    parents: Query<'w, 's, &'static ChildOf>,
    slots: Query<'w, 's, &'static PooledListItem>,
    data: Query<'w, 's, &'static PooledMusicData>,
}

impl MusicRows<'_, '_> {
    pub(crate) fn slot(&self, target: Entity) -> Option<(Entity, &PooledListItem)> {
        std::iter::once(target)
            .chain(self.parents.iter_ancestors::<ChildOf>(target))
            .find_map(|entity| self.slots.get(entity).ok().map(|slot| (entity, slot)))
    }

    pub(crate) fn bound(&self, target: Entity) -> Option<(&MusicListItem, &PooledListItem)> {
        let (entity, slot) = self.slot(target)?;
        Some((&self.data.get(entity).ok()?.0, slot))
    }
}

/// 从列表、行或封面定位最近的数据 owner，不依赖当前可见页面。
#[derive(SystemParam)]
pub(crate) struct MusicListSources<'w, 's> {
    sources: Query<'w, 's, &'static MusicListDataSource>,
    projections: Query<'w, 's, &'static MusicListProjection>,
    rows: MusicRows<'w, 's>,
    remote_covers: Query<'w, 's, &'static RemoteSongCovers>,
    search_lists: Query<'w, 's, &'static super::music_item_menu::SearchMusicList>,
}

impl MusicListSources<'_, '_> {
    pub(super) fn search_list(&self, scope: Entity) -> Option<(Entity, &super::music_item_menu::SearchMusicList)> {
        if self.search_lists.is_empty() {
            return None;
        }
        self.rows
            .parents
            .iter_ancestors::<ChildOf>(scope)
            .find_map(|entity| self.search_lists.get(entity).ok().map(|list| (entity, list)))
    }

    fn search_feedback(&self, row: Entity, music: &MusicMeta) -> Option<&str> {
        self.search_list(row)?.1.message(music)
    }

    pub(crate) fn owner(&self, scope: Entity) -> Option<Entity> {
        self.sources.contains(scope).then_some(scope).or_else(|| {
            self.rows
                .parents
                .iter_ancestors::<ChildOf>(scope)
                .find(|owner| self.sources.contains(*owner))
        })
    }

    pub(crate) fn get(&self, scope: Entity) -> Option<&MusicListDataSource> {
        self.sources.get(self.owner(scope)?).ok()
    }

    pub(crate) fn remote_cover_request(
        &self,
        scope: Entity,
        music: &MusicMeta,
        manual: bool,
    ) -> Option<RequestRemoteSongCover> {
        let owner = self.owner(scope)?;
        let mut request = RequestRemoteSongCover::new(owner, self.sources.get(owner).ok()?, music, manual)?;
        request.source_index = self
            .rows
            .slot(scope)
            .and_then(|(_, slot)| slot.data_index)
            .and_then(|slot| self.source_index(owner, slot));
        Some(request)
    }

    fn resolved_cover_hash<'a>(&'a self, scope: Entity, music: &'a MusicMeta) -> &'a str {
        self.remote_covers
            .get(scope)
            .ok()
            .and_then(|covers| covers.resolved_hash(scope, self.sources.get(scope).ok()?, music))
            .unwrap_or(&music.cover_hash)
    }

    pub(crate) fn display_item(&self, owner: Entity, slot: usize) -> Option<&MusicListItem> {
        let index = self.source_index(owner, slot)?;
        self.sources.get(owner).ok()?.items.get(index)
    }

    fn source_index(&self, owner: Entity, slot: usize) -> Option<usize> {
        match self.projections.get(owner) {
            Ok(projection) => projection.source_index(slot),
            Err(_) => Some(slot),
        }
    }
}

impl MusicListDataSource {
    /// 从音乐列表创建数据源
    pub fn new(musics: Vec<Music>) -> Self {
        let items = musics
            .into_iter()
            .map(|music| MusicListItem {
                music: music.meta,
                playlist_track: None,
                musiclist_track: None,
                unmaterialized_remote: false,
                remote_music_endpoint: None,
            })
            .collect();
        Self {
            zone_queue: None,
            remembered_entry: None,
            items,
            total_count: 0,
            layout_loaded_only: false,
            fully_loaded: true,
            cover_endpoint_id: None,
            remote_context: None,
        }
    }

    /// 从已有的 MusicMeta 列表创建数据源
    pub fn from_metas(items: Vec<MusicMeta>) -> Self {
        let items = items
            .into_iter()
            .map(|music| MusicListItem {
                music,
                playlist_track: None,
                musiclist_track: None,
                unmaterialized_remote: false,
                remote_music_endpoint: None,
            })
            .collect();
        Self {
            zone_queue: None,
            remembered_entry: None,
            items,
            total_count: 0,
            layout_loaded_only: false,
            fully_loaded: true,
            cover_endpoint_id: None,
            remote_context: None,
        }
    }

    pub(crate) fn from_search_metas(items: Vec<MusicMeta>, remote_endpoint_id: Option<String>) -> Self {
        let mut data_source = Self::from_metas(items);
        if remote_endpoint_id.is_some() {
            for item in &mut data_source.items {
                item.unmaterialized_remote = true;
                item.remote_music_endpoint = remote_endpoint_id.clone();
            }
        }
        data_source.cover_endpoint_id = remote_endpoint_id;
        data_source
    }

    pub fn from_playlist_tracks(playlist_id: MusicListId, items: Vec<PlaylistTrackEntry>, total_count: usize) -> Self {
        let items = items
            .into_iter()
            .map(|entry| MusicListItem::from_playlist_track(&playlist_id, entry))
            .collect();
        Self {
            zone_queue: None,
            remembered_entry: None,
            items,
            total_count,
            layout_loaded_only: false,
            fully_loaded: true,
            cover_endpoint_id: None,
            remote_context: None,
        }
    }

    pub fn from_musiclist_tracks(
        musiclist_id: MusicListId,
        items: Vec<PlaylistTrackEntry>,
        total_count: usize,
        allow_remove: bool,
    ) -> Self {
        Self::musiclist_tracks(musiclist_id, items, total_count, true, allow_remove)
    }

    pub fn from_readonly_musiclist_tracks(
        musiclist_id: MusicListId,
        items: Vec<PlaylistTrackEntry>,
        total_count: usize,
    ) -> Self {
        Self::musiclist_tracks(musiclist_id, items, total_count, false, false)
    }

    fn musiclist_tracks(
        musiclist_id: MusicListId,
        items: Vec<PlaylistTrackEntry>,
        total_count: usize,
        allow_move: bool,
        allow_remove: bool,
    ) -> Self {
        let items = items
            .into_iter()
            .map(|item| MusicListItem {
                music: item.music,
                playlist_track: None,
                musiclist_track: Some(MusiclistTrackBinding {
                    musiclist_id: musiclist_id.clone(),
                    entry_id: item.entry_id,
                    music_id: item.music_id,
                    allow_move,
                    allow_remove,
                }),
                unmaterialized_remote: false,
                remote_music_endpoint: None,
            })
            .collect();
        Self {
            zone_queue: None,
            remembered_entry: None,
            items,
            total_count,
            layout_loaded_only: false,
            fully_loaded: true,
            cover_endpoint_id: None,
            remote_context: None,
        }
    }

    /// 已加载前缀布局数量；本地范围总数不会生成未加载的占位行。
    ///
    /// `total_count` 在远端分页场景中由首次 Invoke Return 设置，代表远端完整歌曲数量，
    /// 远端读会话继续使用其完整目录数量，本地只布局当前 items。
    pub fn effective_count(&self) -> usize {
        if !self.layout_loaded_only && self.total_count > 0 {
            self.total_count
        } else {
            self.items.len()
        }
    }

    pub fn get(&self, index: usize) -> Option<&MusicListItem> {
        self.items.get(index)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Replace one mounted music list's data without recreating its scroll owner or rows.
pub(crate) fn replace_music_list_source(world: &mut World, list: Entity, source: MusicListDataSource) {
    let mut owner = list;
    while world.get::<MusicListDataSource>(owner).is_none() {
        let Some(parent) = world.get::<ChildOf>(owner) else {
            return;
        };
        owner = parent.parent();
    }
    if world.get::<MusicListDataSource>(owner) == Some(&source) {
        return;
    }
    let Some(mut config) = world.get_mut::<ui_widget::PooledList>(list) else {
        return;
    };
    let count = source.effective_count();
    if config.total_count != count {
        config.total_count = count;
    }
    drop(config);
    world.entity_mut(owner).insert(source);
    world.entity_mut(list).insert(ui_widget::PooledListInvalidated);
}

// ============================================================================
// 异步封面加载
// ============================================================================

use super::cover_images::CoverLoadResult;

#[derive(Resource)]
pub struct CoverLoadChannel {
    sender: Sender<CoverLoadResult>,
    receiver: Receiver<CoverLoadResult>,
    loading: HashSet<Entity>,
    /// 已发起远端下载请求的 cover hash → 首次请求时间（用于超时重试）
    remote_pending: HashMap<String, Instant>,
    queue_requests: queue_cover::Requests,
}

impl Default for CoverLoadChannel {
    fn default() -> Self {
        let (sender, receiver) = unbounded();
        Self {
            sender,
            receiver,
            loading: HashSet::new(),
            remote_pending: HashMap::new(),
            queue_requests: default(),
        }
    }
}

// ============================================================================
// 辅助函数
// ============================================================================

/// 获取音乐标题
fn music_title(music: &MusicMeta) -> String {
    if !music.title.trim().is_empty() {
        music.title.clone()
    } else if !music.file_name.trim().is_empty() {
        music.file_name.clone()
    } else {
        "—".to_owned()
    }
}

/// 获取艺术家文本
fn music_artist(music: &MusicMeta) -> String {
    if !music.artist_credit.display.is_empty() {
        music.artist_credit.display.clone()
    } else if music.artists.len() > 1 {
        music.artists.join("; ")
    } else if !music.artist.is_empty() {
        music.artist.clone()
    } else if let Some(artist) = music.artists.iter().find(|artist| !artist.is_empty()) {
        artist.clone()
    } else {
        "未知艺术家".to_string()
    }
}

fn queue_music_source(music: &MusicMeta) -> String {
    let credit = music.artist_credit.display.trim();
    let primary = music.artist.trim();
    let artists = || {
        music
            .artists
            .iter()
            .map(|artist| artist.trim())
            .filter(|artist| !artist.is_empty())
    };
    let artist = if !credit.is_empty() {
        credit.to_owned()
    } else if artists().take(2).count() > 1 {
        artists().collect::<Vec<_>>().join("; ")
    } else if !primary.is_empty() {
        primary.to_owned()
    } else {
        artists().next().unwrap_or_default().to_owned()
    };
    if artist.is_empty() || music.album.trim().is_empty() {
        artist
    } else {
        format!("{artist} · {}", music.album.trim())
    }
}

fn music_source(
    item: &MusicListItem,
    catalog: Option<CatalogMusicList>,
    live: Option<&LiveQueueLabel>,
    feedback: Option<&str>,
) -> String {
    if let Some(live) = live {
        return live.provider.clone();
    }
    let music = &item.music;
    if catalog.is_none() && item.playlist_track.is_some() {
        return queue_music_source(music);
    }
    if let Some(message) = feedback {
        return message.to_owned();
    }
    let artist = music_artist(music);
    if catalog.is_some_and(|layout| layout.hide_album) || music.album.is_empty() {
        artist
    } else {
        format!("{artist} · {}", music.album)
    }
}

fn set_row_class(classes: &mut Mut<ClassList>, name: &'static str, active: bool) {
    if classes.contains(name) != active {
        classes.toggle(name);
    }
}

#[derive(Clone)]
struct LiveQueueLabel {
    provider: String,
    badge: String,
}

fn queue_live_label(
    item: &MusicListItem,
    clients: Option<&[lianyin_share::structs::invoke::DiscoveredClientInfo]>,
    i18n: &crate::i18n::I18n,
) -> Option<LiveQueueLabel> {
    let live = item.live_source()?;
    Some(LiveQueueLabel {
        provider: queue_live_provider(live.owner, clients).to_owned(),
        badge: i18n.t("player-queue-live"),
    })
}

fn queue_live_provider(
    owner: Option<lianyin_share::EndpointId>,
    clients: Option<&[lianyin_share::structs::invoke::DiscoveredClientInfo]>,
) -> &str {
    let Some(owner) = owner else { return "" };
    let owner = owner.to_string();
    clients
        .and_then(|clients| clients.iter().find(|client| client.endpoint_id == owner))
        .map_or("", |client| {
            if client.nickname.is_empty() {
                &client.display_name
            } else {
                &client.nickname
            }
        })
}

fn sync_live_provider_names(
    discovery: Option<Res<crate::emit_handler::FrontendNetworkRefreshState>>,
    rows: Query<(Entity, &PooledMusicData, &InheritedVisibility)>,
    children: Query<&Children>,
    mut subtitles: Query<(&mut Text, Option<&Credit>), Or<(With<PooledMusicSource>, With<Credit>)>>,
) {
    let Some(discovery) = discovery.filter(|discovery| discovery.is_changed()) else {
        return;
    };
    let clients = discovery.clients();
    for (entity, item, _) in rows.iter().filter(|(_, _, visibility)| visibility.get()) {
        let Some(live) = item.0.live_source() else { continue };
        let caption = queue_live_provider(live.owner, clients);
        for child in children.iter_descendants(entity) {
            if let Ok((mut text, None | Some(Credit::Artist))) = subtitles.get_mut(child)
                && text.as_str() != caption
            {
                text.0 = caption.to_owned();
            }
        }
    }
}

fn caption_linebreak(feedback: Option<&str>) -> LineBreak {
    if feedback.is_some() {
        LineBreak::WordOrCharacter
    } else {
        LineBreak::NoWrap
    }
}

fn sync_queue_caption_layout(
    captions: Query<(&QueueCaption, &Text, &ChildOf), Changed<Text>>,
    copies: Query<(&Children, &ChildOf)>,
    mut columns: Query<&mut ClassList>,
    mut titles: Query<&mut TextLayout, With<PooledMusicTitle>>,
) {
    for (queue, caption, parent) in &captions {
        if !queue.0 {
            continue;
        }
        let Ok((children, info)) = copies.get(parent.parent()) else {
            continue;
        };
        let title_only = caption.as_str().trim().is_empty();
        if let Ok(mut classes) = columns.get_mut(info.parent()) {
            set_row_class(&mut classes, "track-title-only", title_only);
        }
        for child in children.iter() {
            if let Ok(mut layout) = titles.get_mut(child) {
                let linebreak = if title_only {
                    LineBreak::WordOrCharacter
                } else {
                    LineBreak::NoWrap
                };
                if layout.linebreak != linebreak {
                    layout.linebreak = linebreak;
                }
            }
        }
    }
}

pub(crate) fn music_duration(music: &MusicMeta) -> String {
    if music.duration_ms == 0 {
        return "—".into();
    }
    let total_seconds = music.duration_ms / 1000;
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    format!("{minutes:02}:{seconds:02}")
}

// ============================================================================
// 系统函数
// ============================================================================

/// 重新绑定音乐数据
fn pooled_music_rebind_system(
    mut commands: Commands,
    mut query: Query<(
        Entity,
        &NeedRebind,
        Ref<PooledMusicData>,
        Option<&CatalogMusicList>,
        Option<&mut ClassList>,
    )>,
    children_query: Query<&Children>,
    mut text_query: Query<
        (
            &mut Text,
            Has<PooledMusicTitle>,
            Has<PooledMusicSource>,
            Has<PooledMusicDuration>,
            Option<&Credit>,
            Option<&mut TextLayout>,
        ),
        Or<(
            With<PooledMusicTitle>,
            With<PooledMusicSource>,
            With<PooledMusicDuration>,
            With<Credit>,
        )>,
    >,
    mut cover_query: Query<(&mut ImageNode, &mut PooledMusicCover)>,
    mut drag_handle_slot_query: Query<
        &mut Node,
        (With<PooledPlaylistDragHandleSlot>, Without<PooledMusicMenuActionSlot>),
    >,
    mut menu_action_slot_query: Query<
        &mut Node,
        (With<PooledMusicMenuActionSlot>, Without<PooledPlaylistDragHandleSlot>),
    >,
    mut drag_handle_query: Query<&mut PooledPlaylistDragHandle>,
    labels: (
        Option<Res<crate::i18n::I18n>>,
        Option<Res<crate::emit_handler::FrontendNetworkRefreshState>>,
        Query<&mut Visibility, With<QueueLiveGlyph>>,
    ),
    sources: MusicListSources,
    cache: Option<Res<PlayerStateCache>>,
    playback: (
        Option<Res<CurrentPlayingTrack>>,
        Option<Res<CurrentPlayingPlaylistEntry>>,
        Option<Res<crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection>>,
    ),
    mut pending_scrape: ResMut<PendingScrapeRequest>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let (i18n, discovery, mut live_glyphs) = labels;
    let (current_track, current_entry, projection) = playback;
    let playing_id = current_track.as_ref().and_then(|track| track.0.as_ref());
    let playing_entry_id = current_entry.as_ref().and_then(|entry| entry.0.as_ref());
    let playing_queue = projection
        .as_deref()
        .filter(|_| playing_entry_id.is_some())
        .and_then(|p| p.snapshot())
        .and_then(|s| s.music_list_id.as_deref());
    let mut needs_redraw = false;

    let mut queue_edit_allowed = None;
    for (entity, need_rebind, previous, catalog, mut classes) in query.iter_mut() {
        let Some(owner) = sources.owner(entity) else { continue };
        let Ok(data_source) = sources.sources.get(owner) else {
            continue;
        };
        let private_actions_allowed = data_source.zone_queue.as_ref().is_none_or(|queue| {
            cache
                .as_deref()
                .and_then(|cache| cache.control_authority_snapshot.as_ref())
                .and_then(|snapshot| snapshot.local_endpoint_id)
                == Some(queue.target.host_endpoint_id)
        });
        let menu_actions_allowed = private_actions_allowed
            || data_source.zone_queue.as_ref().is_some_and(|queue| {
                cache.as_deref().is_some_and(|cache| {
                    cache.effective_current_target() == Some(&queue.target)
                        && *queue_edit_allowed.get_or_insert_with(|| {
                            cache.current_action_allowed(
                                lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT,
                            )
                        })
                })
            });
        let index = need_rebind.target_index;

        if let Some(item) = sources
            .source_index(owner, index)
            .and_then(|slot| data_source.items.get(slot))
        {
            needs_redraw = true;
            let music = &item.music;
            let drag_display = if sources
                .projections
                .get(owner)
                .is_ok_and(|projection| projection.indices.is_some())
            {
                Display::None
            } else {
                playlist_row_action_slot_display(item)
            };
            let live = i18n
                .as_deref()
                .and_then(|i18n| queue_live_label(item, discovery.as_deref().and_then(|state| state.clients()), i18n));
            let cover_hash = if live.is_some() {
                ""
            } else {
                sources.resolved_cover_hash(owner, music)
            };
            let retry_unknown_cover =
                cover_hash.is_empty() && data_source.song_cover_endpoint().is_some() && previous.0.music != *music;
            let is_playing = is_pooled_item_playing(item, playing_id, playing_entry_id);
            let feedback = sources.search_feedback(entity, music);
            if let Some(classes) = classes.as_mut() {
                set_playback_classes(
                    classes,
                    is_playing,
                    item,
                    catalog.is_some(),
                    Some(data_source),
                    playing_queue,
                );
                set_row_class(classes, "is-remote", music.origin_type == "Remote");
                set_row_class(classes, "is-placeholder", false);
                set_row_class(classes, "has-feedback", feedback.is_some());
            }

            for descendant in children_query.iter_descendants(entity) {
                if let Ok(mut visibility) = live_glyphs.get_mut(descendant) {
                    visibility.set_if_neq(queue_live_visibility(live.is_some()));
                }
                if let Ok((mut text, is_title, is_source, is_duration, credit, layout)) = text_query.get_mut(descendant)
                {
                    if is_source
                        && let Some(mut layout) = layout
                        && layout.linebreak != caption_linebreak(feedback)
                    {
                        layout.linebreak = caption_linebreak(feedback);
                    }
                    let value = if is_title {
                        music_title(music)
                    } else if is_source {
                        music_source(item, catalog.copied(), live.as_ref(), feedback)
                    } else if is_duration {
                        live.as_ref()
                            .map_or_else(|| music_duration(music), |live| live.badge.clone())
                    } else if let Some(part) = credit {
                        part.value(music, live.as_ref(), catalog.is_some_and(|c| c.hide_album))
                    } else {
                        continue;
                    };
                    if text.as_str() != value {
                        **text = value;
                    }
                }

                // 更新封面
                if let Ok((mut image_node, mut cover)) = cover_query.get_mut(descendant) {
                    if live.is_some() {
                        if image_node.image != Handle::default() {
                            cover.retire_image(&mut image_node);
                            image_node.image = Handle::default();
                        }
                        image_node.color = Color::NONE;
                    } else if previous.0.live_source().is_some() {
                        image_node.color = Color::WHITE;
                    }
                    if cover.music_id != music.id || cover.cover_hash != cover_hash {
                        // Shared cover loads install strong handles. Settled can
                        // also mean a settled failure with a built-in placeholder.
                        let keep_loaded_image = cover.load == CoverLoad::Settled
                            && image_node.image.is_strong()
                            && !cover_hash.is_empty()
                            && cover.cover_hash == cover_hash;
                        if !keep_loaded_image {
                            cover.retire_image(&mut image_node);
                        }
                        cover.music_id.clone_from(&music.id);
                        cover.cover_hash = cover_hash.to_owned();
                        if !keep_loaded_image {
                            if image_node.image != Handle::default() {
                                image_node.image = Handle::default();
                            }
                            cover.load = CoverLoad::Local;
                        }
                    } else if retry_unknown_cover {
                        cover.load = CoverLoad::Local;
                    }
                    if live.is_some() {
                        cover.load = CoverLoad::Settled;
                    }
                }

                if let Ok(mut node) = drag_handle_slot_query.get_mut(descendant)
                    && node.display != drag_display
                {
                    node.display = drag_display;
                }

                if let Ok(mut node) = menu_action_slot_query.get_mut(descendant) {
                    let display = if menu_actions_allowed {
                        music_item_menu_slot_display(item)
                    } else {
                        Display::None
                    };
                    if node.display != display {
                        node.display = display;
                    }
                }

                if let Ok(mut handle) = drag_handle_query.get_mut(descendant) {
                    handle.set_if_neq(playlist_drag_handle_binding(index, item));
                }
            }

            if !previous.is_added() || previous.0 != *item {
                commands.entity(entity).try_insert(PooledMusicData(item.clone()));
            }
            // Zero means unknown, including completed basic extraction. The
            // backend only promotes pending work; it never retries completed
            // rows solely because this optional value remains unknown.
            if music.duration_ms == 0 {
                pending_scrape
                    .by_endpoint
                    .entry(
                        data_source
                            .remote_context
                            .as_ref()
                            .map(|context| context.endpoint_id.clone()),
                    )
                    .or_default()
                    .push(music.id.clone());
                pending_scrape.last_scroll_time = Instant::now();
            }
        } else if index < data_source.effective_count() {
            needs_redraw = true;
            if let Some(classes) = classes.as_mut() {
                set_row_class(classes, "is-playing", false);
                set_row_class(classes, "is-remembered", false);
                set_row_class(classes, "has-feedback", false);
                set_row_class(classes, "is-remote", false);
                set_row_class(classes, "is-accented", false);
                set_row_class(classes, "is-placeholder", true);
            }
            // 占位符：数据尚未到达（后续分页正在拉取中）
            for descendant in children_query.iter_descendants(entity) {
                if let Ok((mut text, is_title, is_source, is_duration, credit, _)) = text_query.get_mut(descendant) {
                    let value = if is_title {
                        Some("加载中…")
                    } else if is_source || is_duration || credit.is_some() {
                        Some("")
                    } else {
                        None
                    };
                    if let Some(value) = value
                        && text.as_str() != value
                    {
                        **text = value.into();
                    }
                }

                if let Ok((mut image_node, mut cover)) = cover_query.get_mut(descendant) {
                    cover.retire_image(&mut image_node);
                    if !cover.cover_hash.is_empty() {
                        cover.cover_hash.clear();
                    }
                    cover.load = CoverLoad::Settled;
                    if image_node.image != Handle::default() {
                        image_node.image = Handle::default();
                    }
                }

                if let Ok(mut node) = drag_handle_slot_query.get_mut(descendant)
                    && node.display != Display::None
                {
                    node.display = Display::None;
                }

                if let Ok(mut node) = menu_action_slot_query.get_mut(descendant)
                    && node.display != Display::None
                {
                    node.display = Display::None;
                }

                if let Ok(mut handle) = drag_handle_query.get_mut(descendant) {
                    handle.set_if_neq(PooledPlaylistDragHandle {
                        playlist_id: None,
                        entry_id: None,
                        data_index: index,
                    });
                }
            }

            commands
                .entity(entity)
                .try_insert(PooledMusicData(MusicListItem::default()));
        }

        commands.entity(entity).remove::<NeedRebind>();
    }

    if needs_redraw {
        request_ui_redraw_burst_now(&mut burst, &mut redraw, "pooled-music-rebind");
    }
}

/// 在后台线程启动封面加载任务
fn spawn_cover_load_tasks(
    mut commands: Commands,
    mut cover_query: Query<(Entity, &mut PooledMusicCover, &InheritedVisibility)>,
    clips: Query<(&bevy::ui::CalculatedClip, &UiGlobalTransform)>,
    mut channel: ResMut<CoverLoadChannel>,
    mut covers: ResMut<super::cover_images::CoverImages>,
    ctx: Res<ResourceClientCtx>,
    sources: MusicListSources,
    mut demand: Option<ResMut<ui_widget::UiUpdateDemand>>,
) {
    const MAX_SPAWNS_PER_FRAME: usize = 5;
    const REMOTE_RETRY_SECS: u64 = 3;
    let mut spawns_this_frame = 0;

    // 清理超时的 remote_pending 条目，允许重试
    let now = Instant::now();
    channel
        .remote_pending
        .retain(|_, requested_at| now.duration_since(*requested_at).as_secs() < REMOTE_RETRY_SECS);

    for (entity, mut cover, visibility) in &mut cover_query {
        if cover.load == CoverLoad::Settled || channel.loading.contains(&entity) {
            continue;
        }
        if spawns_this_frame >= MAX_SPAWNS_PER_FRAME {
            break;
        }
        if cover.load == CoverLoad::Local
            && cover.cover_hash.is_empty()
            && sources.get(entity).is_some_and(|source| source.zone_queue.is_some())
        {
            cover.load = CoverLoad::ZoneMiss(None);
        }
        if matches!(cover.load, CoverLoad::ZoneMiss(_)) {
            let visible = visibility.get()
                && clips
                    .get(entity)
                    .ok()
                    .is_none_or(|(clip, transform)| clip.contains_point(transform.translation));
            if queue_cover::ready(&mut cover, visible, now, demand.as_deref_mut()) && !channel.queue_requests.full() {
                if channel
                    .queue_requests
                    .start(&mut commands, &sources, entity, &cover.cover_hash)
                {
                    spawns_this_frame += 1;
                }
                cover.load = CoverLoad::Settled;
            }
            continue;
        }
        if !visibility.get() {
            continue;
        }
        if let Some(requested_at) = channel.remote_pending.get(&cover.cover_hash) {
            if let Some(demand) = demand.as_deref_mut() {
                demand.wake_at(*requested_at + Duration::from_secs(REMOTE_RETRY_SECS));
            }
            continue;
        }
        if cover.cover_hash.is_empty() {
            cover.load = CoverLoad::Settled;
            let music_id = cover.music_id.clone();
            if let Some(request) = sources.remote_cover_request(
                entity,
                &MusicMeta {
                    id: music_id.clone(),
                    ..default()
                },
                false,
            ) {
                commands.trigger(request);
                spawns_this_frame += 1;
                continue;
            }
            let sender = ctx.invoke_sender.clone();
            ctx.rt.spawn(async move {
                let _ = sender
                    .ensure_covers(EnsureCoversInvoke {
                        music_ids: vec![music_id],
                        ..Default::default()
                    })
                    .await;
            });
            spawns_this_frame += 1;
            continue;
        }
        let cover_hash = cover.cover_hash.clone();
        channel.loading.insert(entity);

        covers.request_reusing(&cover_hash, entity, &channel.sender, &ctx.rt, cover.retired.take());

        spawns_this_frame += 1;
    }
}

/// 处理后台线程返回的封面加载结果
fn handle_cover_load_results(
    mut cover_query: Query<(&mut ImageNode, &mut PooledMusicCover)>,
    mut channel: ResMut<CoverLoadChannel>,
    ctx: Res<ResourceClientCtx>,
    sources: MusicListSources,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    const MAX_RESULTS_PER_FRAME: usize = 10;
    let mut remote_fetch_hashes: HashMap<String, Vec<String>> = HashMap::new();
    let mut ensure_hashes = Vec::new();

    for _ in 0..MAX_RESULTS_PER_FRAME {
        let Ok(result) = channel.receiver.try_recv() else {
            break;
        };

        channel.loading.remove(&result.entity);

        let Ok((mut image_node, mut cover)) = cover_query.get_mut(result.entity) else {
            continue;
        };
        if cover.cover_hash != result.cover_hash || cover.load != CoverLoad::Local {
            continue;
        }
        if let Some(img) = result.image {
            image_node.image = img.image;
            image_node.rect = img.rect;
            cover.load = CoverLoad::Settled;
            channel.remote_pending.remove(&result.cover_hash);
            continue;
        }

        let source = sources.get(result.entity);
        if source.is_some_and(|source| source.zone_queue.is_some()) {
            cover.load = CoverLoad::ZoneMiss(None);
        } else if !channel.remote_pending.contains_key(&result.cover_hash) {
            channel.remote_pending.insert(result.cover_hash.clone(), Instant::now());
            if let Some(endpoint) = source.and_then(MusicListDataSource::song_cover_endpoint) {
                remote_fetch_hashes
                    .entry(endpoint.to_owned())
                    .or_default()
                    .push(result.cover_hash);
            } else {
                ensure_hashes.push(result.cover_hash);
            }
        }
    }

    if !channel.receiver.is_empty() {
        redraw.write(RequestRedraw);
    }
    // 批量发起远端封面下载
    for (endpoint_id, cover_hashes) in remote_fetch_hashes {
        let invoke_sender = ctx.invoke_sender.clone();
        ctx.rt.spawn(async move {
            let _ = invoke_sender
                .fetch_remote_covers(FetchRemoteCoversInvoke {
                    endpoint_id,
                    cover_hashes,
                })
                .await;
        });
    }

    // 无 remote_context 时通过 ensure_covers 补全
    if !ensure_hashes.is_empty() {
        let invoke_sender = ctx.invoke_sender.clone();
        ctx.rt.spawn(async move {
            let _ = invoke_sender
                .ensure_covers(EnsureCoversInvoke {
                    cover_hashes: ensure_hashes,
                    ..Default::default()
                })
                .await;
        });
    }
}

// ============================================================================
// 正在播放高亮
// ============================================================================

/// 当 CurrentPlayingTrack 变化时，更新所有可见音乐项的高亮状态
fn update_playing_highlight(
    sources: MusicListSources,
    current_track: Res<CurrentPlayingTrack>,
    current_entry: Option<Res<CurrentPlayingPlaylistEntry>>,
    projection: Option<Res<crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection>>,
    // A binding being replaced in this frame projects its own playback state.
    mut items: Query<(Entity, &PooledMusicData, Has<CatalogMusicList>, &mut ClassList), Without<NeedRebind>>,
) {
    let entry_changed = current_entry.as_ref().is_some_and(|entry| entry.is_changed());
    if !current_track.is_changed() && !entry_changed {
        return;
    }

    let playing_id = current_track.0.as_ref();
    let playing_entry_id = current_entry.as_ref().and_then(|entry| entry.0.as_ref());
    let playing_queue = projection
        .as_deref()
        .filter(|_| playing_entry_id.is_some())
        .and_then(|p| p.snapshot())
        .and_then(|s| s.music_list_id.as_deref());

    for (entity, data, catalog, mut classes) in items.iter_mut() {
        let is_playing = is_pooled_item_playing(&data.0, playing_id, playing_entry_id);

        set_playback_classes(
            &mut classes,
            is_playing,
            &data.0,
            catalog,
            sources.get(entity),
            playing_queue,
        );
    }
}

fn is_remembered_item(item: &MusicListItem, source: Option<&MusicListDataSource>, playing_queue: Option<&str>) -> bool {
    item.playlist_track.as_ref().is_some_and(|track| {
        // The actual playing Queue already has a live cursor; don't show an older second marker.
        playing_queue != Some(track.playlist_id.as_str())
            && source.and_then(|source| source.remembered_entry.as_ref()) == Some(&track.entry_id)
    })
}

fn set_playback_classes(
    classes: &mut Mut<ClassList>,
    playing: bool,
    item: &MusicListItem,
    catalog: bool,
    source: Option<&MusicListDataSource>,
    playing_queue: Option<&str>,
) {
    // Row reuse only changes roles. The containing surface supplies their
    // colors, including after a palette switch or a remote/local rebind.
    set_row_class(classes, "is-playing", playing);
    set_row_class(
        classes,
        "is-accented",
        playing && !catalog && item.playlist_track.is_none(),
    );
    set_row_class(
        classes,
        "is-remembered",
        !playing && is_remembered_item(item, source, playing_queue),
    );
}

fn is_pooled_item_playing(
    item: &MusicListItem,
    playing_id: Option<&MusicId>,
    playing_entry_id: Option<&MusicListEntryId>,
) -> bool {
    if let Some(track) = item.playlist_track.as_ref() {
        return playing_entry_id.is_some_and(|entry_id| track.entry_id == *entry_id);
    }

    playing_id.is_some_and(|id| id == item.reference_music_id() || id == &item.music.id)
}

type ActionSlot = (
    Or<(With<PooledMusicMenuActionSlot>, With<queue_feedback::Action>)>,
    Without<PooledMusicActionsBar>,
);

fn sync_music_action_bar_display(
    changed_bars: Query<Entity, (With<PooledMusicActionsBar>, Changed<Children>)>,
    changed_slots: Query<&ChildOf, (ActionSlot, Changed<Node>)>,
    mut bars: Query<(&Children, &mut Node), With<PooledMusicActionsBar>>,
    slots: Query<&Node, ActionSlot>,
) {
    // A rebind can change a slot without changing its parent. Adding or
    // removing a recovery action changes the parent's child list instead.
    for bar in changed_bars.iter().chain(changed_slots.iter().map(ChildOf::parent)) {
        let Ok((children, mut node)) = bars.get_mut(bar) else {
            continue;
        };
        let has_visible_slot = children
            .iter()
            .any(|child| slots.get(child).is_ok_and(|slot| slot.display != Display::None));
        let display = if has_visible_slot { Display::Flex } else { Display::None };
        if node.display != display {
            node.display = display;
        }
    }
}

fn is_queue_working_order_not_ready(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.to_string() == "queue_working_order_not_ready")
}

pub(crate) fn on_music_item_remove_requested(
    ev: On<RemoveMusicItemRequested>,
    mut commands: Commands,
    mut sorts: Query<(&mut PlaylistCurrentSort, &PlaylistPageSourceContext)>,
    cache: Option<Res<PlayerStateCache>>,
    surfaces: crate::ui::view::playlist::surface::QueueSurfaces,
    sources: Query<&MusicListDataSource>,
    drag_state: Option<Res<PlaylistDragState>>,
) {
    let Some(MusicItemRemoveTarget::Queue {
        container,
        queue,
        entry_id,
    }) = ev.0.remove.as_ref()
    else {
        return;
    };
    let playlist_id = &queue.queue_id;
    if drag_state.as_deref().is_some_and(PlaylistDragState::is_busy) {
        return;
    }
    let Some(container_id) = *container else { return };
    if surfaces.active_owner(container_id).is_none() {
        return;
    }
    if !sources.get(container_id).is_ok_and(|source| {
        source.zone_queue.as_ref() == Some(queue)
            && source.items.iter().any(|item| {
                item.playlist_track
                    .as_ref()
                    .is_some_and(|track| track.playlist_id == *playlist_id && track.entry_id == *entry_id)
            })
    }) {
        return;
    }
    let Ok((mut current, context)) = sorts.get_mut(container_id) else {
        return;
    };
    let Some(cache) = cache.as_deref() else { return };
    if current.playlist_id != *playlist_id
        || context.queue_id != *playlist_id
        || context.source_target != queue.target
        || playlist_membership_edit_disabled(&current)
        || !playlist_queue_edit_allowed(cache, context)
    {
        return;
    }
    let Some(authority) = cache.current_playback_guard() else {
        return;
    };
    let Some(generation) = current.write_gate.begin_mutation() else {
        return;
    };
    let queue = queue.clone();
    let authority_revision = context.authority_revision;
    let entry_id = entry_id.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .remove_playlist_track(RemovePlaylistTrackInvoke {
                zone_target: queue.target.clone(),
                remote: authority.remote,
                playlist_id: queue.queue_id.clone(),
                entry_id: entry_id.clone(),
            })
            .await;
        let committed = result
            .as_ref()
            .ok()
            .filter(|outcome| outcome.receipt.queue == queue)
            .and_then(|outcome| outcome.receipt.result.as_ref().ok());
        let removed = committed.is_some();
        // Missing/unknown terminal state may also mean the Queue disappeared.
        let refresh_workspace = committed.is_none_or(|commit| commit.version.is_none());
        let warning_key = match &result {
            Ok(outcome) if removed && !outcome.issues.is_empty() => Some("playlist-remove-incomplete"),
            Ok(_) if removed => None,
            Err(error) if is_queue_working_order_not_ready(error) => Some("playlist-remove-pending"),
            _ => Some("playlist-remove-failed"),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let current_owner = world.get::<PlaylistCurrentSort>(container_id).is_some_and(|current| {
                current.playlist_id == queue.queue_id && current.write_gate.owns_mutation(generation)
            }) && world
                .get::<PlaylistPageSourceContext>(container_id)
                .is_some_and(|context| {
                    context.source_target == queue.target
                        && context.queue_id == queue.queue_id
                        && context.authority_revision == authority_revision
                });
            if !current_owner {
                return;
            }
            if removed {
                crate::ui::view::playlist::native::prepare_rebind_focus(world, container_id);
                world.commands().trigger(PlaylistTrackRemovedLocally {
                    queue: queue.clone(),
                    entry_id,
                });
            }
            let mut refresh = crate::ui::view::playlist::mutation_refresh_request(
                queue.queue_id,
                container_id,
                generation,
                None,
                None,
                warning_key,
            );
            refresh.refresh_workspace = refresh_workspace;
            world.commands().trigger(refresh);
        });
        Ok(cq)
    }));
}

// ============================================================================
// 刮削优先级请求 flush
// ============================================================================

/// 去抖后批量发送 request_scrape，将可见区域未刮削歌曲标记为 high_priority
fn flush_pending_scrapes(
    mut pending: ResMut<PendingScrapeRequest>,
    mut demand: ResMut<UiUpdateDemand>,
    mut commands: Commands,
) {
    if pending.by_endpoint.is_empty() {
        return;
    }
    let deadline = pending.last_scroll_time + Duration::from_millis(200);
    if Instant::now() < deadline {
        demand.wake_at(deadline);
        return;
    }
    for (endpoint_id, music_ids) in std::mem::take(&mut pending.by_endpoint) {
        commands.trigger(AsyncTask::spawn(move |ivk| async move {
            let _ = ivk.request_scrape(RequestScrapeInvoke { music_ids, endpoint_id }).await;
            Ok(CommandQueue::default())
        }));
    }
}

// ============================================================================
// 元数据更新处理
// ============================================================================

/// Resolve the delivered metadata batch without changing retained references or storing another alias map.
fn projected_metadata<'a>(
    item: &MusicListItem,
    metas: &HashMap<&str, &'a MusicMeta>,
    redirects: &HashMap<&str, &str>,
) -> Option<&'a MusicMeta> {
    fn resolve<'a>(
        id: &str,
        metas: &HashMap<&str, &'a MusicMeta>,
        redirects: &HashMap<&str, &str>,
    ) -> Option<&'a MusicMeta> {
        let mut current = id;
        for _ in 0..=redirects.len() {
            if let Some(meta) = metas.get(current) {
                return Some(*meta);
            }
            current = *redirects.get(current)?;
        }
        None
    }
    // Member references survive a merge and may later resolve independently again.
    resolve(item.reference_music_id().as_str(), metas, redirects)
        .or_else(|| resolve(item.music.id.as_str(), metas, redirects))
}

fn on_music_metadata_updated(
    ev: On<MusicMetadataUpdated>,
    cache: Option<Res<PlayerStateCache>>,
    mut sources: Query<(Entity, &mut MusicListDataSource)>,
    parents: Query<&ChildOf>,
    pool_query: Query<(Entity, &PooledMusicData, &PooledListItem)>,
    mut commands: Commands,
) {
    let update_map: HashMap<&str, &MusicMeta> = ev.0.metas.iter().map(|m| (m.id.as_str(), m)).collect();
    let redirects: HashMap<&str, &str> =
        ev.0.redirects
            .iter()
            .map(|route| (route.previous_id.as_str(), route.effective_id.as_str()))
            .collect();

    // 更新 MusicListDataSource 中的匹配项
    let mut changed_owners = HashSet::new();
    for (owner, mut data_source) in &mut sources {
        if data_source.zone_queue.as_ref().is_some_and(|queue| {
            cache
                .as_deref()
                .and_then(|cache| cache.control_authority_snapshot.as_ref())
                .and_then(|snapshot| snapshot.local_endpoint_id)
                != Some(queue.target.host_endpoint_id)
        }) {
            continue;
        }
        let mut changed = false;
        for item in &mut data_source.bypass_change_detection().items {
            if let Some(updated) = projected_metadata(item, &update_map, &redirects)
                && item.music != *updated
            {
                item.music = updated.clone();
                changed = true;
            }
        }
        if changed {
            data_source.set_changed();
            changed_owners.insert(owner);
        }
    }

    // 对已绑定的池化项触发 NeedRebind
    for (entity, pool_data, list_item) in &pool_query {
        // Match MusicListSources: the nearest source owns the row, even when an
        // outer mounted list also changed in the same metadata batch.
        let owner = std::iter::once(entity)
            .chain(parents.iter_ancestors::<ChildOf>(entity))
            .find(|owner| sources.contains(*owner));
        if !owner.is_some_and(|owner| changed_owners.contains(&owner)) {
            continue;
        }
        if projected_metadata(&pool_data.0, &update_map, &redirects).is_some_and(|meta| *meta != pool_data.0.music)
            && let Some(idx) = list_item.data_index
        {
            commands.entity(entity).insert(NeedRebind { target_index: idx });
        }
    }
}

/// 远端封面下载完成：从 remote_pending 移除已下载的 hash，使下帧重新尝试加载
fn on_remote_covers_downloaded(
    ev: On<RemoteCoversDownloaded>,
    mut channel: ResMut<CoverLoadChannel>,
    mut covers: Query<(Entity, &mut PooledMusicCover)>,
) {
    for (entity, mut cover) in &mut covers {
        if ev.0.cover_hashes.contains(&cover.cover_hash) {
            cover.load = CoverLoad::Local;
        } else if ev.0.settled_hashes.contains(&cover.cover_hash)
            && channel.remote_pending.contains_key(&cover.cover_hash)
            && !channel.loading.contains(&entity)
        {
            cover.load = CoverLoad::Settled;
        }
    }
    let downloaded: HashSet<&str> =
        ev.0.cover_hashes
            .iter()
            .chain(&ev.0.settled_hashes)
            .map(|s| s.as_str())
            .collect();
    channel
        .remote_pending
        .retain(|hash, _| !downloaded.contains(hash.as_str()));
}

// ============================================================================
// 点击事件处理
// ============================================================================

/// 音乐项点击处理：根据当前路由构建播放上下文并触发播放
pub(crate) fn on_music_item_click(
    ev: On<TapActivate>,
    mut commands: Commands,
    query: Query<(Entity, &PooledMusicData)>,
    router: Res<PageNavigationState>,
    lib_ctx: Res<ResLibraryDetailContext>,
    searches: Query<&crate::ui::view::home::CompletedSearch>,
    sources: MusicListSources,
    queue_windows: Query<&QueueWindowState>,
    library_sort_query: Query<&LibraryDetailCurrentSort>,
    songs_sort_query: Query<(&SongsCurrentSort, &crate::ui::catalog_source::MusicView)>,
    cache: Option<Res<PlayerStateCache>>,
) {
    let Ok((_, PooledMusicData(item))) = query.get(ev.event_target()) else {
        return;
    };
    let music = &item.music;
    let music_id = item.reference_music_id().clone();

    info!("Music item clicked: {}", music.title);

    let Some(frame) = router.current() else {
        warn!("Music item clicked but router has no current frame");
        return;
    };
    let route_id = frame.route_id.as_str();
    let params = &frame.params;
    let data_source = sources.get(ev.event_target());
    if let Some(queue) = data_source.and_then(|source| source.zone_queue.as_ref()) {
        let Some(track) = item
            .playlist_track
            .as_ref()
            .filter(|track| track.playlist_id == queue.queue_id)
        else {
            return;
        };
        let Some(cache) = cache.as_deref() else { return };
        let version = sources
            .owner(ev.event_target())
            .and_then(|owner| queue_windows.get(owner).ok())
            .map(|window| &window.version);
        select_queue_entry(
            &mut commands,
            cache,
            &queue.target,
            &queue.queue_id,
            &track.entry_id,
            music,
            version,
        );
        return;
    }
    let ordered_ids = || ordered_music_ids_from_data_source(data_source);
    let default_sort = SourceSortDescriptor {
        field: SortField::Title,
        order: SortOrder::Asc,
    };
    let (source_context, source_descriptor, remote_context) = if let Some(search) = sources
        .owner(ev.event_target())
        .and_then(|owner| searches.get(owner).ok())
    {
        let (context, descriptor) = search.playback();
        (context, Some(descriptor), None)
    } else {
        match route_id {
            R_PLAYLIST_DETAIL | R_PLAYLISTS => {
                warn!("Queue row has no complete source binding");
                return;
            }
            R_ALBUM_DETAIL | R_ARTIST_DETAIL => {
                use crate::ui::catalog_source::CatalogSource;
                if params.raw("name").is_none() {
                    return;
                }
                let source = if route_id == R_ALBUM_DETAIL {
                    CatalogSource::album(params)
                } else {
                    CatalogSource::artist(params)
                };
                let (context, descriptor) = source.playback(ordered_ids());
                (context, Some(descriptor), None)
            }
            R_LIBRARY_DETAIL => {
                let Some(meta) = lib_ctx.meta.as_ref() else {
                    warn!("library_detail route but ResLibraryDetailContext empty");
                    return;
                };
                let sort = frame
                    .instance()
                    .and_then(|page| library_sort_query.get(page).ok())
                    .map(|sort| SourceSortDescriptor {
                        field: sort.sort_field,
                        order: sort.sort_order,
                    })
                    .unwrap_or(default_sort);
                let music_ids = ordered_ids();
                let library_id = meta.id.clone();
                let play_scope = LibraryPlayScope::Directory;
                let (descriptor, remote) = if let Some(endpoint_id) = lib_ctx.endpoint_id.as_ref() {
                    let visible_tracks = data_source
                        .filter(|s| s.fully_loaded)
                        .map(|s| s.items.iter().map(|i| (&i.music).into()).collect())
                        .unwrap_or_default();
                    (
                        CompleteSourceDescriptor::RemoteLibrary {
                            endpoint_id: endpoint_id.clone(),
                            library_id: library_id.clone(),
                            library_name: meta.name.clone(),
                            include_children: false,
                            play_scope,
                            sort,
                            visible_tracks,
                        },
                        Some(RemotePlayContext {
                            endpoint_id: endpoint_id.clone(),
                            library_id: library_id.clone(),
                        }),
                    )
                } else {
                    (
                        CompleteSourceDescriptor::Library {
                            library_id: library_id.clone(),
                            include_children: false,
                            play_scope,
                            sort,
                            visible_music_ids_hint: music_ids.clone(),
                        },
                        None,
                    )
                };
                (
                    PlaySourceContext::Library {
                        library_id,
                        play_scope,
                        music_ids,
                    },
                    Some(QueueSourceDescriptor::Complete(descriptor)),
                    remote,
                )
            }
            R_MUSICLIST_DETAIL => {
                let Some(track) = item.musiclist_track.as_ref() else {
                    warn!("Musiclist row has no current entry binding");
                    return;
                };
                (
                    PlaySourceContext::Musiclist {
                        musiclist_id: track.musiclist_id.clone(),
                        entry_id: Some(track.entry_id.clone()),
                    },
                    None,
                    None,
                )
            }
            R_SONGS | R_COLLECTED => {
                let music_ids = ordered_ids();
                let Some((sort, view)) = frame.instance().and_then(|page| songs_sort_query.get(page).ok()) else {
                    return;
                };
                let descriptor = sort.source(view.personal(), &music_ids);
                (PlaySourceContext::AllSongs { music_ids }, Some(descriptor), None)
            }
            _ => {
                warn!("Music item clicked from unsupported route: {}", route_id);
                return;
            }
        }
    };

    let Some(guard) =
        crate::ui::playback_projection::selection_feedback::selection_guard(&mut commands, cache.as_deref(), None)
    else {
        return;
    };

    let zone_id = guard.target.zone_id.clone();
    let feedback_zone_id = zone_id.clone();
    let selection = music.selection.clone();
    let task = crate::ui::playback_projection::selection_feedback::selection_task(
        &mut commands,
        guard.clone(),
        Some(music.clone()),
        async move |ivk| {
            let result = ivk
                .play_music(LianYinInvoke {
                    selection,
                    music_id: music_id.clone(),
                    guard,
                    source_context,
                    source_descriptor,
                    remote_context,
                })
                .await;
            if result.is_ok() {
                info!("Playing music id {}", music_id);
            }
            Ok(crate::ui::playback_projection::selection_feedback::selection_result(
                result,
                "play_music",
                Some(feedback_zone_id),
            ))
        },
    );
    commands.trigger(task);
}

fn ordered_music_ids_from_data_source(data_source: Option<&MusicListDataSource>) -> Vec<MusicId> {
    data_source
        .map(|items| {
            items
                .items
                .iter()
                .map(|item| item.reference_music_id().clone())
                .collect()
        })
        .unwrap_or_default()
}

// ============================================================================
// 创建池化音乐项
// ============================================================================

/// 创建单个池化音乐列表项
///
/// 构建包含封面、信息、操作槽的列表项 Bundle。
/// UI 布局参照原型 `MusicList.tsx`：
///
/// ```text
/// +------------------------------------------------------------------+
/// | [Cover]  Title                            | 00:00 | [+][-]?    |
/// |          Artist · Album                   |       |            |
/// +------------------------------------------------------------------+
/// ```
fn queue_live_visibility(live: bool) -> Visibility {
    if live {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

fn queue_live_glyph(icons: &SvgIconsArc, live: bool) -> impl Bundle + use<> {
    (
        QueueLiveGlyph,
        queue_live_visibility(live),
        Name::new("queue-live-glyph"),
        ClassList::new("queue-live-glyph"),
        Node {
            position_type: PositionType::Absolute,
            width: percent(100),
            height: percent(100),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        },
        Pickable::IGNORE,
        children![(
            icons.radio(),
            Node {
                width: px(18),
                height: px(18),
                ..default()
            },
            Pickable::IGNORE,
        )],
    )
}

pub(crate) fn select_queue_entry(
    commands: &mut Commands,
    cache: &PlayerStateCache,
    target: &lianyin_share::structs::zone_control::ZoneTarget,
    queue_id: &str,
    entry: &MusicListEntryId,
    music: &MusicMeta,
    version: Option<&lianyin_share::structs::zone_control::ZoneQueueReadVersion>,
) {
    use crate::ui::playback_projection::selection_feedback::{entry_selection_task, selection_guard};
    use lianyin_share::structs::{
        invoke::{ControlZonePlaybackInvoke, PlayPlaylistInvoke},
        zone_control::{ZoneCommand, ZoneQueueRef},
    };
    let Some(guard) = selection_guard(commands, Some(cache), Some(target)) else {
        return;
    };
    let target = target.clone();
    let queue_id = queue_id.to_owned();
    let entry_id = entry.clone();
    let task = if guard.target == target {
        let params = ControlZonePlaybackInvoke {
            target,
            remote: guard.remote,
            command: ZoneCommand::SelectEntry { queue_id, entry_id },
        };
        entry_selection_task(commands, guard, Some(music.clone()), async move |sender| {
            sender.control_zone_playback(params).await
        })
    } else {
        let Some(version) = version else { return };
        let params = PlayPlaylistInvoke {
            guard: guard.clone(),
            source: ZoneQueueRef { target, queue_id },
            expected_version: Some(version.clone()),
            entry_id: Some(entry_id),
        };
        entry_selection_task(commands, guard, Some(music.clone()), async move |sender| {
            sender.play_playlist(params).await
        })
    };
    commands.trigger(task);
}

#[cfg(test)]
fn music_item_content(data_index: usize, item: &MusicListItem, icons: &SvgIconsArc) -> impl Bundle {
    music_item_content_for_layout(
        data_index,
        item,
        icons,
        &PooledMusicListContent::default(),
        Default::default(),
        None,
        None,
    )
}

fn music_item_content_for_layout(
    data_index: usize,
    item: &MusicListItem,
    icons: &SvgIconsArc,
    context: &PooledMusicListContent,
    (menu_label, move_label): (String, String),
    live: Option<LiveQueueLabel>,
    feedback: Option<&str>,
) -> impl Bundle + use<> {
    let music = &item.music;
    let catalog = context.catalog;
    let queue_row = context.playlist_drag.is_some() || item.playlist_track.is_some();
    let movable = queue_row || context.musiclist_drag.is_some() || item.musiclist_track.is_some();

    let title_text = music_title(music);
    let source_text = music_source(item, catalog, live.as_ref(), feedback);
    let duration_text = live
        .as_ref()
        .map_or_else(|| music_duration(music), |live| live.badge.clone());
    let cover_hash = if live.is_some() {
        String::new()
    } else {
        music.cover_hash.clone()
    };

    let credit = |part: Credit, class: &'static str| {
        (
            ClassList::new(class),
            ui_widget::text_clip_node(),
            Pickable::IGNORE,
            children![(
                Text::new(part.value(music, live.as_ref(), catalog.is_some_and(|c| c.hide_album))),
                part,
                TextLayout::no_wrap(),
                ui_widget::ui_text_font(13.),
                Pickable::IGNORE,
            )],
        )
    };
    let credits = (!context.compact).then(|| {
        [
            credit(Credit::Artist, "track-column-artist"),
            credit(Credit::Album, "track-column-album"),
        ]
    });
    let glyph_icons = icons.clone();

    // 固定封面槽位：未加载、加载失败或没有封面时均保留布局。
    let cover = (
        ClassList::new("ordinary-music-cover"),
        PooledMusicCover {
            music_id: music.id.clone(),
            load: if live.is_some() {
                CoverLoad::Settled
            } else {
                CoverLoad::Local
            },
            cover_hash,
            retired: None,
        },
        ImageNode {
            image_mode: bevy::ui::widget::NodeImageMode::Stretch,
            ..default()
        },
        Node {
            width: Val::Px(44.0),
            height: Val::Px(44.0),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            flex_shrink: 0.0,
            margin: UiRect::right(Val::Px(12.0)),
            ..default()
        },
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        Children::spawn(SpawnWith(move |cover: &mut ChildSpawner| {
            if queue_row {
                cover.spawn(queue_live_glyph(&glyph_icons, live.is_some()));
            }
            // A virtual slot can return to a file after displaying a live source.
            cover.spawn((
                ClassList::new("ordinary-catalog-track-glyph"),
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::ZERO,
                    top: Val::ZERO,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border_radius: BorderRadius::all(Val::Px(8.0)),
                    ..default()
                },
                Pickable::IGNORE,
                children![
                    (
                        glyph_icons.play_filled(),
                        ClassList::new("ordinary-catalog-glyph-play"),
                        Node {
                            width: Val::Px(16.0),
                            height: Val::Px(16.0),
                            ..default()
                        },
                        TextColor(Color::WHITE),
                        Pickable::IGNORE
                    ),
                    (
                        glyph_icons.audio_lines(),
                        ClassList::new("ordinary-catalog-glyph-current"),
                        Node {
                            width: Val::Px(16.0),
                            height: Val::Px(16.0),
                            ..default()
                        },
                        TextColor(Color::WHITE),
                        Pickable::IGNORE
                    ),
                ],
            ));
        })),
    );

    // 标题
    let title = (
        PooledMusicTitle,
        ClassList::new("ordinary-music-title"),
        Text::new(title_text),
        (
            Node {
                overflow: Overflow::hidden(),
                max_height: if queue_row { px(40) } else { Val::Auto },
                ..default()
            },
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                weight: bevy::text::FontWeight::SEMIBOLD,
                ..default()
            },
            bevy::text::LineHeight::Px(20.0),
        ),
        TextLayout {
            linebreak: LineBreak::NoWrap,
            ..Default::default()
        },
        bevy::app::PropagateOver::<TextColor>::default(),
    );

    let source = (
        PooledMusicSource,
        QueueCaption(queue_row),
        ClassList::new("ordinary-music-source track-caption"),
        Text::new(source_text),
        (
            Node {
                overflow: Overflow::hidden(),
                ..default()
            },
            TextFont {
                font_size: bevy::text::FontSize::Px(12.0),
                ..default()
            },
            bevy::text::LineHeight::Px(120.0 / 7.0),
        ),
        TextLayout::linebreak(caption_linebreak(feedback)),
    );

    let main_info = (
        ClassList::new("ordinary-music-copy"),
        Node {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::Percent(0.0),
            justify_content: JustifyContent::Center,
            row_gap: Val::Px(2.0),
            column_gap: Val::Px(4.0),
            min_width: Val::Px(0.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        children![title, source],
    );

    // 时长
    let duration = (
        PooledMusicDuration,
        ClassList::new("ordinary-music-duration"),
        Text::new(duration_text),
        (
            Node {
                width: Val::Auto,
                min_width: Val::Px(32.0),
                ..default()
            },
            TextFont {
                font_size: bevy::text::FontSize::Px(12.0),
                ..default()
            },
            TextLayout {
                justify: Justify::Right,
                linebreak: bevy::text::LineBreak::NoWrap,
                ..default()
            },
        ),
        bevy::text::LineHeight::Px(120.0 / 7.0),
    );

    let minor_info = (
        ClassList::new("ordinary-music-time"),
        Node {
            align_items: AlignItems::Center,
            justify_content: JustifyContent::FlexEnd,
            width: Val::Auto,
            flex_shrink: 0.0,
            ..default()
        },
        children![duration],
    );

    // Info 区域
    let info = (
        ClassList::new("ordinary-music-info"),
        Node {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::Percent(0.0),
            min_width: Val::Px(0.0),
            align_items: AlignItems::Center,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        Children::spawn((
            Spawn(main_info),
            SpawnIter(credits.into_iter().flatten()),
            Spawn(minor_info),
        )),
    );

    use ui_widget::design_system::{self as ds, ButtonKind};
    let menu_action_slot = (
        PooledMusicMenuActionSlot,
        Node {
            display: music_item_menu_slot_display(item),
            ..default()
        },
        children![(
            Name::new("ordinary_music_item_menu"),
            ds::icon_button_root(menu_label, ButtonKind::Ghost),
            MusicItemMenuButton,
            Node::default(),
            children![(
                icons.more(),
                Node {
                    width: Val::Px(20.0),
                    height: Val::Px(20.0),
                    ..default()
                },
                TextColor::default(),
                Pickable::IGNORE,
            )],
        )],
    );

    let drag_handle_slot = movable.then(|| {
        let (button, hovered, tab, mut classes, accessible) = ds::icon_button_root(move_label, ButtonKind::Ghost);
        classes.add("ordinary-music-grip");
        let drag_handle_button = (
            button,
            hovered,
            tab,
            classes,
            accessible,
            Node::default(),
            playlist_drag_handle_binding(data_index, item),
            children![ds::button_icon(icons.grip_vertical())],
            ui_widget::ScrollGestureCapture,
        );

        (
            PooledPlaylistDragHandleSlot,
            Node {
                display: playlist_row_action_slot_display(item),
                align_items: AlignItems::Center,
                ..default()
            },
            children![drag_handle_button],
        )
    });

    let actions = (
        PooledMusicActionsBar,
        ClassList::new("ordinary-music-actions"),
        Node {
            display: Display::None,
            align_items: AlignItems::Center,
            row_gap: Val::Px(4.0),
            column_gap: Val::Px(4.0),
            flex_shrink: 0.0,
            padding: UiRect::left(Val::Px(0.0)),
            ..default()
        },
        children![menu_action_slot],
    );

    // 内层样式容器
    let inner_style = (
        ClassList::new("ordinary-music-row-content"),
        Node {
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            align_items: AlignItems::Center,
            padding: UiRect::new(
                Val::Px(if queue_row { 0.0 } else { 6.0 }),
                Val::ZERO,
                Val::ZERO,
                Val::ZERO,
            ),
            overflow: Overflow::hidden(),
            ..default()
        },
        Children::spawn((
            SpawnIter(drag_handle_slot.into_iter()),
            Spawn(cover),
            Spawn(info),
            Spawn(actions),
        )),
    );

    (
        Name::new("pooled_music_item"),
        PooledMusicData(item.clone()),
        Button,
        UiTransform::default(),
        children![inner_style],
    )
}

// Existing business tests construct a single slot without the pool scheduler.
#[cfg(test)]
pub fn create_pooled_music_item(data_index: usize, item: &MusicListItem, gap: f32, icons: &SvgIconsArc) -> impl Bundle {
    (
        PooledListItem {
            data_index: Some(data_index),
        },
        Visibility::Inherited,
        Node {
            position_type: PositionType::Absolute,
            top: Val::Px(ui_widget::calculate_item_top(data_index, MUSIC_ITEM_HEIGHT, gap)),
            height: Val::Px(MUSIC_ITEM_HEIGHT),
            width: Val::Percent(100.0),
            border_radius: BorderRadius::all(Val::Px(12.0)),
            ..default()
        },
        NeedRebind {
            target_index: data_index,
        },
        music_item_content(data_index, item, icons),
    )
}

fn playlist_drag_handle_binding(data_index: usize, item: &MusicListItem) -> PooledPlaylistDragHandle {
    PooledPlaylistDragHandle {
        playlist_id: item
            .playlist_track
            .as_ref()
            .map(|track| track.playlist_id.clone())
            .or_else(|| item.musiclist_track.as_ref().map(|track| track.musiclist_id.clone())),
        entry_id: item
            .playlist_track
            .as_ref()
            .map(|track| track.entry_id.clone())
            .or_else(|| item.musiclist_track.as_ref().map(|track| track.entry_id.clone())),
        data_index,
    }
}

fn playlist_row_action_slot_display(item: &MusicListItem) -> Display {
    if item.playlist_track.is_some() || item.musiclist_track.as_ref().is_some_and(|track| track.allow_move) {
        Display::Flex
    } else {
        Display::None
    }
}

fn music_item_menu_slot_display(item: &MusicListItem) -> Display {
    if item.reference_music_id().as_str().is_empty()
        || (item.unmaterialized_remote && item.remote_music_endpoint.is_none())
    {
        Display::None
    } else {
        Display::Flex
    }
}

// ============================================================================
// 表头组件
// ============================================================================

/// 通用音乐列表表头
///
/// 列宽与 `create_pooled_music_item` 保持一致:
/// `cover w-12 | 信息 flex-1 | 时长 w-16`
pub fn music_table_header(i18n: &crate::i18n::I18n) -> impl Bundle {
    (
        Name::new("music_table_header"),
        Node {
            align_items: AlignItems::Center,
            padding: UiRect::axes(Val::Px(24.0), Val::Px(4.0)),
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            border: UiRect::bottom(Val::Px(1.0)),
            flex_shrink: 0.0,
            ..default()
        },
        ThemeBorderColor(tokens::BORDER),
        children![
            (Node {
                width: Val::Px(48.0),
                ..default()
            },), // cover spacer
            (
                Text::new(i18n.t("table-title")),
                (
                    Node {
                        flex_grow: 1.0,
                        flex_shrink: 1.0,
                        flex_basis: Val::Percent(0.0),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                ),
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
            (
                Text::new(i18n.t("table-duration")),
                (
                    Node {
                        width: Val::Px(64.0),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                    TextLayout {
                        justify: Justify::Right,
                        ..default()
                    },
                ),
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
        ],
    )
}

#[cfg(test)]
pub(crate) mod tests {
    /// Install the real range/row consumer without disk-cover or scrape task producers.
    pub(crate) fn install_catalog_pool(app: &mut App) {
        app.add_plugins(ui_widget::PooledListPlugin)
            .init_resource::<PendingScrapeRequest>()
            .init_resource::<UiRedrawBurst>()
            .add_message::<RequestRedraw>()
            .add_systems(
                Update,
                (
                    build_music_pool.in_set(ui_widget::PooledListSystems::Build),
                    pooled_music_rebind_system.in_set(ui_widget::PooledListSystems::Bind),
                )
                    .chain(),
            );
    }

    #[tokio::test]
    async fn e10_auxiliary_row_success_survives_late_failure_until_install() {
        let mut app = App::new();
        app.init_resource::<Assets<Image>>()
            .init_resource::<CoverLoadChannel>()
            .add_message::<bevy::window::RequestRedraw>();
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(4);
        let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        app.insert_resource(crate::ResourceClientCtx {
            invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
            emt_rx,
            rt: tokio::runtime::Handle::current(),
        });
        app.add_systems(Update, handle_cover_load_results)
            .add_observer(on_remote_covers_downloaded);
        let hash = "successful-other-source".to_owned();
        let entity = app
            .world_mut()
            .spawn((
                ImageNode::default(),
                PooledMusicCover {
                    music_id: MusicId::new(),
                    cover_hash: hash.clone(),
                    load: CoverLoad::Local,
                    retired: None,
                },
            ))
            .id();
        let initial = app.world().get::<ImageNode>(entity).unwrap().image.clone();
        app.world_mut()
            .resource_mut::<CoverLoadChannel>()
            .remote_pending
            .insert(hash.clone(), Instant::now());
        app.world_mut().trigger(RemoteCoversDownloaded(
            lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                cover_hashes: vec![hash.clone()],
                ..Default::default()
            },
        ));
        app.world_mut().trigger(RemoteCoversDownloaded(
            lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                settled_hashes: vec![hash.clone()],
                ..Default::default()
            },
        ));
        assert_eq!(
            app.world().get::<PooledMusicCover>(entity).unwrap().load,
            CoverLoad::Local
        );
        let loaded = crate::ui::widget::cover_images::LoadedCover::add(
            Image::default(),
            &mut app.world_mut().resource_mut::<Assets<Image>>(),
        );
        app.world()
            .resource::<CoverLoadChannel>()
            .sender
            .send(CoverLoadResult {
                entity,
                cover_hash: hash,
                image: Some(loaded),
                request_id: 0,
            })
            .unwrap();
        app.update();
        assert_eq!(
            app.world().get::<PooledMusicCover>(entity).unwrap().load,
            CoverLoad::Settled
        );
        assert_ne!(app.world().get::<ImageNode>(entity).unwrap().image, initial);
    }
    use crate::router_setup::{PageArgs, TestNavigationPlugin};
    use bevy::ui_widgets::Activate;
    use bevy::{app::Update, prelude::Messages, window::RequestRedraw};
    use bevy::{
        camera::NormalizedRenderTarget,
        picking::{
            backend::HitData,
            pointer::{Location, PointerButton, PointerId},
        },
    };
    use lianyin_share::structs::invoke::{GetPlaylistTracksReturn, PlaylistTrackEntry};
    use lianyin_share::structs::music::{MusicId, MusicListEntryId, MusicMeta};
    use lianyin_share::structs::player_state::{
        PlaybackOrderMode, PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneInfo,
    };
    use lianyin_share::structs::playlist_order::{
        PlaylistEditableAuthoritySnapshot, PlaylistMoveAuthorityGuard, QueueWorkingOrderSummary,
        ResolvedPlaylistTrackOrderView, WorkingBaseKind, WorkingOrderAuthorityState,
    };
    use lianyin_share::structs::query::PlayCursor;

    use super::*;

    use crate::ui::view::playlist::{
        PlaylistViewPlugin, UiPlaylistContainer, test_playlist_current_sort, test_playlist_current_sort_with_authority,
    };
    use crate::ui::widget::music_item_menu::{MusicItemMenuButton, MusicItemMenuPlugin, RemoveMusicItemAction};
    use crate::{invoke_sender::InvokeSender, plugin::AsyncTask};
    use lianyin_share::structs::invoke::Ivk;
    use tokio::sync::mpsc;

    #[test]
    fn queue_caption_yields_to_the_title_until_the_provider_is_known() {
        use bevy::ecs::system::RunSystemOnce;
        let owner = crate::zone_test_support::target("fixture").host_endpoint_id;
        let client = serde_json::from_value(serde_json::json!({
            "endpoint_id": owner.to_string(),
            "display_name": "Receiver",
            "nickname": "Living room",
            "device_type": "Desktop",
            "is_reachable": true,
        }))
        .unwrap();
        let clients = [client];
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy_resvg::prelude::SvgPlugin));
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        let world = app.world_mut();
        world.spawn(create_pooled_music_item(
            0,
            &playlist_item("stream", "entry"),
            MUSIC_ITEM_GAP,
            &icons,
        ));
        let title = world
            .query_filtered::<Entity, With<PooledMusicTitle>>()
            .single(world)
            .unwrap();
        let caption = world
            .query_filtered::<Entity, With<PooledMusicSource>>()
            .single(world)
            .unwrap();
        for (snapshot, expected, linebreak) in [
            (None, "", LineBreak::WordOrCharacter),
            (Some(clients.as_slice()), "Living room", LineBreak::NoWrap),
        ] {
            let provider = queue_live_provider(Some(owner), snapshot);
            assert_eq!(provider, expected);
            world.get_mut::<Text>(caption).unwrap().0 = provider.to_string();
            world.run_system_once(sync_queue_caption_layout).unwrap();
            assert_eq!(world.get::<TextLayout>(title).unwrap().linebreak, linebreak);
        }
    }

    #[test]
    fn catalog_rebind_keeps_slots_and_projects_subtitles_and_current_marker() {
        // T1: exercise the real rebind consumer against two retained catalog slots.
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<PendingScrapeRequest>();
        world.init_resource::<UiRedrawBurst>();
        world.init_resource::<Messages<RequestRedraw>>();
        let first = MusicMeta {
            id: MusicId::new(),
            title: "雾的背面".into(),
            artist: "谷川".into(),
            album: "近乎白".into(),
            duration_ms: 276000,
            ..default()
        };
        let second = MusicMeta {
            id: MusicId::new(),
            title: "飞蛾与传说".into(),
            artist: "空房间".into(),
            album: "Moths & Legends".into(),
            duration_ms: 286000,
            ..default()
        };
        let data = MusicListDataSource::from_metas(vec![first.clone(), second]);
        let owner = world.spawn(data.clone()).id();
        world.insert_resource(CurrentPlayingTrack(Some(first.id)));
        let mut retained = Vec::new();
        for hide_album in [false, true] {
            let row = world
                .spawn((
                    ChildOf(owner),
                    PooledMusicData(data.items[0].clone()),
                    PooledListItem { data_index: Some(0) },
                    NeedRebind { target_index: 0 },
                    CatalogMusicList { hide_album },
                    ClassList::new("ordinary-catalog-track"),
                ))
                .id();
            let title = world.spawn((ChildOf(row), PooledMusicTitle, Text::new("old"))).id();
            let source = world.spawn((ChildOf(row), PooledMusicSource, Text::new("old"))).id();
            retained.push((row, title, source));
        }
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        assert_eq!(world.get::<Text>(retained[0].2).unwrap().0, "谷川 · 近乎白");
        assert_eq!(world.get::<Text>(retained[1].2).unwrap().0, "谷川");
        for &(row, title, _) in &retained {
            assert!(world.get::<ClassList>(row).unwrap().contains("is-playing"));
            assert!(world.get::<ThemeTextColor>(title).is_none());
            assert!(!world.get::<ClassList>(row).unwrap().contains("is-accented"));
        }
        world.clear_trackers();
        for &(row, _, _) in &retained {
            world.entity_mut(row).insert(NeedRebind { target_index: 0 });
        }
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        for &(row, _, _) in &retained {
            assert!(
                !world.entity(row).get_ref::<ClassList>().unwrap().is_changed(),
                "an equivalent rebind must not dirty glyph state"
            );
            world
                .entity_mut(row)
                .insert((PooledListItem { data_index: Some(1) }, NeedRebind { target_index: 1 }));
        }
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        assert_eq!(world.get::<Text>(retained[0].2).unwrap().0, "空房间 · Moths & Legends");
        assert_eq!(world.get::<Text>(retained[1].2).unwrap().0, "空房间");
        for &(row, title, _) in &retained {
            assert!(!world.get::<ClassList>(row).unwrap().contains("is-playing"));
            assert_eq!(world.get::<Text>(title).unwrap().0, "飞蛾与传说");
            assert_eq!(world.get::<Children>(row).unwrap().len(), 2);
        }
    }

    #[test]
    fn retained_music_lists_rebind_from_their_own_data_after_metadata_changes() {
        // T1: coexisting local lists and a host entry with the same MusicId exercise the real observer/rebind boundary.
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<PendingScrapeRequest>();
        world.init_resource::<UiRedrawBurst>();
        world.init_resource::<Messages<RequestRedraw>>();
        world.add_observer(on_music_metadata_updated);
        let mut first = MusicMeta {
            id: MusicId::new(),
            title: "Queue song".into(),
            ..default()
        };
        let second = MusicMeta {
            id: MusicId::new(),
            title: "Other page".into(),
            ..default()
        };
        let first_source = MusicListDataSource::from_metas(vec![first.clone()]);
        let second_source = MusicListDataSource::from_metas(vec![second.clone()]);
        let a = world.spawn(first_source.clone()).id();
        let b = world.spawn(second_source.clone()).id();
        let local = crate::zone_test_support::target("local");
        let remote = lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
            zone_id: "room".into(),
        };
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&lianyin_share::structs::player_state::ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 1,
            authority: lianyin_share::structs::player_state::ZoneControlAuthorityState::Active { target: local },
            summaries: vec![],
        });
        world.insert_resource(cache);
        let mut host_source = MusicListDataSource::from_metas(vec![MusicMeta {
            title: "Host title".into(),
            ..first.clone()
        }]);
        host_source.zone_queue = Some(lianyin_share::structs::zone_control::ZoneQueueRef {
            target: remote,
            queue_id: "host-queue".into(),
        });
        let host = world.spawn(host_source.clone()).id();
        let mut titles = Vec::new();
        let mut rows = Vec::new();
        for (owner, source) in [(a, first_source), (b, second_source), (host, host_source)] {
            let row = world
                .spawn((
                    ChildOf(owner),
                    PooledMusicData(source.items[0].clone()),
                    PooledListItem { data_index: Some(0) },
                    NeedRebind { target_index: 0 },
                ))
                .id();
            rows.push(row);
            titles.push(world.spawn((ChildOf(row), PooledMusicTitle, Text::new("old"))).id());
        }
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        first.title = "Updated queue song".into();
        world.trigger(MusicMetadataUpdated(vec![first.clone()].into()));
        world.flush();
        assert!(world.get::<NeedRebind>(rows[0]).is_some());
        assert!(world.get::<NeedRebind>(rows[1]).is_none());
        assert!(
            world.get::<NeedRebind>(rows[2]).is_none(),
            "local metadata cannot invalidate the same-ID host entry"
        );
        assert_eq!(
            world.get::<MusicListDataSource>(host).unwrap().items[0].music.title,
            "Host title"
        );
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        assert_eq!(world.get::<Text>(titles[0]).unwrap().0, "Updated queue song");
        assert_eq!(world.get::<Text>(titles[1]).unwrap().0, "Other page");
        assert_eq!(world.get::<Text>(titles[2]).unwrap().0, "Host title");
        world.trigger(MusicMetadataUpdated(vec![first].into()));
        world.flush();
        assert!(
            rows.iter().all(|row| world.get::<NeedRebind>(*row).is_none()),
            "unchanged owners do not rebind"
        );
    }

    #[tokio::test]
    async fn retained_lists_scrape_each_owners_tracks_at_its_own_endpoint() {
        // T2: production rebind/flush, deadline handoff and typed Invoke for local/remote owners.
        use bevy::ecs::system::RunSystemOnce;
        #[derive(Resource, Default)]
        struct ScrapeTasks(Vec<AsyncTask>);
        let mut app = App::new();
        app.init_resource::<PendingScrapeRequest>()
            .init_resource::<UiUpdateDemand>()
            .init_resource::<UiRedrawBurst>()
            .init_resource::<ScrapeTasks>()
            .add_message::<RequestRedraw>()
            .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<ScrapeTasks>| {
                tasks.0.push(AsyncTask(event.0.take()));
            });
        let local_id = test_music_id("local-scrape");
        let remote_id = test_music_id("remote-scrape");
        for (id, endpoint) in [(local_id.clone(), None), (remote_id.clone(), Some("peer-a"))] {
            let mut source = MusicListDataSource::from_metas(vec![MusicMeta {
                id,
                duration_ms: 0,
                ..default()
            }]);
            source.remote_context = endpoint.map(|endpoint| RemoteContext {
                endpoint_id: endpoint.into(),
                library_id: "remote-library".into(),
            });
            let row_data = PooledMusicData(source.items[0].clone());
            let owner = app.world_mut().spawn(source).id();
            app.world_mut()
                .spawn((ChildOf(owner), row_data, NeedRebind { target_index: 0 }));
        }
        app.world_mut().run_system_once(pooled_music_rebind_system).unwrap();
        app.world_mut().flush();
        // Set the debounce input on either side of its deadline without waiting for the clock.
        let last_bind = Instant::now() + Duration::from_secs(30);
        app.world_mut().resource_mut::<PendingScrapeRequest>().last_scroll_time = last_bind;
        app.world_mut().run_system_once(flush_pending_scrapes).unwrap();
        assert_eq!(
            app.world().resource::<UiUpdateDemand>().deadline(),
            Some(last_bind + Duration::from_millis(200)),
            "the host must wake after the debounce even if scrolling has stopped"
        );
        assert!(app.world().resource::<ScrapeTasks>().0.is_empty());

        app.world_mut().resource_mut::<PendingScrapeRequest>().last_scroll_time =
            Instant::now() - Duration::from_millis(201);
        app.world_mut().run_system_once(flush_pending_scrapes).unwrap();
        app.world_mut().flush();
        let tasks = std::mem::take(&mut app.world_mut().resource_mut::<ScrapeTasks>().0);
        let mut requests = HashMap::new();
        for mut task in tasks {
            let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
            let invocation = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            match ivk_rx.recv().await.unwrap() {
                Ivk::RequestScrape(reply, request) => {
                    assert!(requests.insert(request.endpoint_id, request.music_ids).is_none());
                    reply.send(Ok(())).unwrap();
                }
                _ => panic!("expected metadata scrape request"),
            }
            invocation.await.unwrap().unwrap();
        }
        assert_eq!(requests.len(), 2, "coexisting owners must not share one endpoint slot");
        assert_eq!(requests.get(&None), Some(&vec![local_id]));
        assert_eq!(requests.get(&Some("peer-a".into())), Some(&vec![remote_id]));
    }

    #[test]
    fn music_slot_construction_preserves_owner_and_consumes_build_request() {
        // T2: real row construction and ECS expansion must agree on interaction ownership.
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<bevy_resvg::prelude::SvgAsset>();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons });
        app.add_systems(Update, build_music_pool);
        let list = app
            .world_mut()
            .spawn((
                MusicListDataSource::from_metas(vec![MusicMeta::default(); 40]),
                ui_widget::PooledListBundle::new(40, 64.0, 12.0),
            ))
            .id();
        let content = app
            .world_mut()
            .spawn((
                PooledMusicListContent {
                    playlist_drag: Some(crate::ui::view::playlist::PlaylistDragVisualRow {
                        playlist_id: "queue".into(),
                        container_id: list,
                    }),
                    ..default()
                },
                ChildOf(list),
            ))
            .id();
        for index in [22, 23, 24] {
            app.world_mut().spawn((
                ui_widget::pooled_item_container(index, 64.0, 12.0),
                ui_widget::PooledListOwner(list),
                ui_widget::NeedBuild,
                NeedRebind { target_index: index },
                ChildOf(content),
            ));
        }
        app.update();
        let mut rows: Vec<_> = app
            .world_mut()
            .query::<(
                &PooledListItem,
                &ChildOf,
                &Button,
                &crate::ui::view::playlist::PlaylistDragVisualRow,
                &NeedRebind,
            )>()
            .iter(app.world())
            .map(|(row, parent, _, drag, rebind)| {
                assert_eq!(parent.parent(), content);
                assert_eq!(drag.playlist_id, "queue");
                assert_eq!(drag.container_id, list);
                assert_eq!(row.data_index, Some(rebind.target_index));
                rebind.target_index
            })
            .collect();
        rows.sort_unstable();
        assert_eq!(rows, vec![22, 23, 24]);
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ui_widget::NeedBuild>>()
                .iter(app.world())
                .count(),
            0
        );
        app.update();
        assert_eq!(app.world_mut().query::<&PooledListItem>().iter(app.world()).count(), 3);
    }
    #[test]
    fn music_pool_expansion_rebinds_and_requests_redraw_in_the_resize_update() {
        // T2: range calculation, deferred row creation and binding must finish without another scroll.
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), ui_widget::PooledListPlugin))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .init_resource::<PendingScrapeRequest>()
            .init_resource::<UiRedrawBurst>()
            .add_message::<RequestRedraw>();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons: icons.clone() });
        let mut data = MusicListDataSource::from_metas(
            (0..50)
                .map(|index| MusicMeta {
                    id: test_music_id(&format!("song-{index}")),
                    title: format!("Song {index}"),
                    duration_ms: 1000,
                    ..default()
                })
                .collect(),
        );
        for (index, item) in data.items.iter_mut().enumerate() {
            item.musiclist_track = Some(MusiclistTrackBinding {
                musiclist_id: "collection".into(),
                entry_id: test_entry_id(&format!("entry-{index}")),
                music_id: item.music.id.clone(),
                allow_move: true,
                allow_remove: true,
            });
        }
        let list = app
            .world_mut()
            .spawn((
                ui_widget::PooledListBundle::new(50, 64.0, 12.0),
                ComputedNode {
                    size: Vec2::new(900.0, 800.0),
                    inverse_scale_factor: 1.0,
                    ..default()
                },
            ))
            .id();
        let content = app
            .world_mut()
            .spawn((
                PooledMusicListContent {
                    musiclist_drag: Some(crate::ui::view::musiclist::MusiclistDragVisualRow {
                        musiclist_id: "collection".into(),
                        container_id: list,
                    }),
                    ..default()
                },
                ChildOf(list),
            ))
            .id();
        for index in 0..22 {
            app.world_mut().spawn((
                create_pooled_music_item(index, &data.items[index], 12.0, &icons),
                ChildOf(content),
            ));
        }
        app.world_mut().entity_mut(list).insert(data);
        app.add_systems(
            Update,
            (
                build_music_pool.in_set(ui_widget::PooledListSystems::Build),
                pooled_music_rebind_system.in_set(ui_widget::PooledListSystems::Bind),
            )
                .chain(),
        );
        app.update();
        app.world_mut().get_mut::<ComputedNode>(list).unwrap().size.y = 1800.0;
        let mut redraw = app.world().resource::<Messages<RequestRedraw>>().get_cursor_current();
        app.update();
        assert_eq!(app.world_mut().query::<&PooledListItem>().iter(app.world()).count(), 35);
        assert!(
            app.world_mut()
                .query::<&NeedRebind>()
                .iter(app.world())
                .next()
                .is_none()
        );
        assert!(
            redraw
                .read(app.world().resource::<Messages<RequestRedraw>>())
                .next()
                .is_some()
        );
        let mut rows = app.world_mut().query::<(
            Entity,
            &PooledListItem,
            &crate::ui::view::musiclist::MusiclistDragVisualRow,
        )>();
        let added: Vec<_> = rows
            .iter(app.world())
            .map(|(entity, item, drag)| {
                assert_eq!(drag.musiclist_id, "collection");
                assert_eq!(drag.container_id, list);
                (entity, item.data_index.unwrap())
            })
            .collect();
        assert_eq!(added.len(), 13);
        for (row, index) in added {
            let mut children = app.world_mut().query::<&Children>();
            let descendants: Vec<_> = children.query(app.world()).iter_descendants::<Children>(row).collect();
            assert!(descendants.iter().any(|entity| {
                app.world()
                    .get::<Text>(*entity)
                    .is_some_and(|text| text.0 == format!("Song {index}"))
            }));
            assert!(descendants.iter().any(|entity| {
                app.world()
                    .get::<PooledPlaylistDragHandle>(*entity)
                    .is_some_and(|handle| {
                        handle.data_index == index && handle.playlist_id.as_deref() == Some("collection")
                    })
            }));
            assert!(
                descendants
                    .iter()
                    .any(|entity| app.world().get::<MusicItemMenuButton>(*entity).is_some())
            );
        }
    }

    #[derive(Resource, Default)]
    struct CapturedRemoveTasks(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct CapturedRemoveRefreshes(Vec<crate::ui::view::playlist::RefreshPlaylistView>);

    fn capture_remove_task(mut ev: On<AsyncTask>, mut tasks: ResMut<CapturedRemoveTasks>) {
        tasks.0.push(AsyncTask(ev.0.take()));
    }

    fn capture_remove_refresh(
        ev: On<crate::ui::view::playlist::RefreshPlaylistView>,
        mut refreshes: ResMut<CapturedRemoveRefreshes>,
    ) {
        refreshes.0.push(ev.event().clone());
    }

    fn home_search_play_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(TestNavigationPlugin::default())
            .init_resource::<CapturedRemoveTasks>()
            .init_resource::<ResLibraryDetailContext>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .add_observer(capture_remove_task)
            .add_observer(on_music_item_click);
        register_page_fixture(
            &mut app,
            R_HOME,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_HOME, PageArgs::new()))
        })
        .expect("navigation resources")
        .expect("home route queues");
        crate::router_setup::test_support::settle_navigation(&mut app);
        app
    }

    fn test_music_id(seed: &str) -> MusicId {
        let mut bytes = [0_u8; 16];
        for (index, byte) in seed.bytes().enumerate() {
            let primary = index % 16;
            let secondary = (index * 7 + 3) % 16;
            bytes[primary] = bytes[primary].wrapping_add(byte);
            bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        uuid::Uuid::from_bytes(bytes).into()
    }

    #[test]
    fn music_file_name_title_priority() {
        let mut music = MusicMeta {
            title: "  标签  ".into(),
            file_name: " 01 - 夜航.flac ".into(),
            ..default()
        };
        assert_eq!(music_title(&music), "  标签  ");
        music.title = " \t".into();
        assert_eq!(music_title(&music), " 01 - 夜航.flac ");
        music.file_name = " \t".into();
        assert_eq!(music_title(&music), "—");
    }

    #[test]
    fn music_file_name_metadata_event_rebinds_current_row() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<PendingScrapeRequest>();
        world.init_resource::<UiRedrawBurst>();
        world.init_resource::<Messages<RequestRedraw>>();
        world.add_observer(on_music_metadata_updated);
        let mut meta = MusicMeta {
            id: MusicId::new(),
            title: "标签".into(),
            duration_ms: 1000,
            ..default()
        };
        let other = MusicMeta {
            id: MusicId::new(),
            file_name: "other.flac".into(),
            duration_ms: 1000,
            ..default()
        };
        let mut data = MusicListDataSource::from_metas(vec![meta.clone(), other.clone()]);
        data.items[0].unmaterialized_remote = true;
        let row = world
            .spawn((
                data,
                PooledMusicData(MusicListItem {
                    music: meta.clone(),
                    ..default()
                }),
                PooledListItem { data_index: Some(0) },
            ))
            .id();
        let title = world.spawn((Text::new("标签"), PooledMusicTitle, ChildOf(row))).id();
        meta.title.clear();
        world.trigger(MusicMetadataUpdated(vec![meta.clone()].into()));
        world.flush();
        assert!(world.get::<NeedRebind>(row).is_some());
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        assert_eq!(world.get::<Text>(title).unwrap().0, "—");
        meta.file_name = "01 - 夜航.flac".into();
        world.trigger(MusicMetadataUpdated(vec![meta.clone()].into()));
        world.flush();
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        assert_eq!(world.get::<Text>(title).unwrap().0, "01 - 夜航.flac");
        assert!(
            world
                .get::<MusicListDataSource>(row)
                .expect("row fixture owns its source")
                .items[0]
                .music
                .title
                .is_empty()
        );
        // Local, remote, Favorites/Collection and Queue contexts share this row projection.
        for (remote, playlist_track, musiclist_track) in [
            (false, None, None),
            (true, None, None),
            (
                false,
                None,
                Some(MusiclistTrackBinding {
                    music_id: meta.id.clone(),
                    allow_move: true,
                    allow_remove: false,
                    ..default()
                }),
            ),
            (
                false,
                None,
                Some(MusiclistTrackBinding {
                    music_id: meta.id.clone(),
                    allow_move: true,
                    allow_remove: true,
                    ..default()
                }),
            ),
            (
                false,
                Some(PlaylistTrackBinding {
                    live_source: None,
                    playlist_id: "queue".into(),
                    entry_id: MusicListEntryId::new(),
                    music_id: meta.id.clone(),
                }),
                None,
            ),
        ] {
            let item = MusicListItem {
                music: meta.clone(),
                unmaterialized_remote: remote,
                remote_music_endpoint: None,
                playlist_track,
                musiclist_track,
            };
            world
                .get_mut::<MusicListDataSource>(row)
                .expect("row fixture owns its source")
                .items[0] = item;
            world.entity_mut(row).insert(NeedRebind { target_index: 0 });
            world.run_system_once(pooled_music_rebind_system).unwrap();
            world.flush();
            assert_eq!(world.get::<Text>(title).unwrap().0, "01 - 夜航.flac");
        }
        // Reuse the same physical row for a different ID before a late metadata event.
        world.get_mut::<PooledListItem>(row).unwrap().data_index = Some(1);
        world.entity_mut(row).insert(NeedRebind { target_index: 1 });
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        world.trigger(MusicMetadataUpdated(vec![meta].into()));
        world.flush();
        assert!(world.get::<NeedRebind>(row).is_none());
        assert_eq!(world.get::<Text>(title).unwrap().0, "other.flac");
        assert_eq!(world.get::<PooledMusicData>(row).unwrap().0.music.id, other.id);
    }

    #[test]
    fn music_metadata_identity_projection_preserves_fixed_list_entries_and_rebinds_the_visible_row() {
        use bevy::ecs::system::RunSystemOnce;
        use lianyin_share::structs::{emit::MusicMetadataUpdatedMsg, resource::MusicIdentityRedirect};
        // T1: actual metadata observer and pooled row consumer, with retained Queue/Collection bindings.
        for source_kind in ["collection", "readonly-snapshot", "queue"] {
            let mut world = World::new();
            world.init_resource::<PendingScrapeRequest>();
            world.init_resource::<UiRedrawBurst>();
            world.init_resource::<Messages<RequestRedraw>>();
            world.add_observer(on_music_metadata_updated);
            let old = MusicMeta {
                id: MusicId::new(),
                title: "Original".into(),
                duration_ms: 1000,
                ..default()
            };
            let mut adopted = MusicMeta {
                id: MusicId::new(),
                title: "Adopted".into(),
                duration_ms: 60_000,
                ..default()
            };
            let entries = [
                MusicListEntryId::new(),
                MusicListEntryId::new(),
                MusicListEntryId::new(),
            ];
            let tracks = [&old, &adopted, &old]
                .into_iter()
                .enumerate()
                .map(|(i, music)| PlaylistTrackEntry {
                    live_source: None,
                    entry_id: entries[i].clone(),
                    sort_order: i as i64,
                    music_id: music.id.clone(),
                    music: music.clone(),
                })
                .collect();
            let source = match source_kind {
                "collection" => MusicListDataSource::from_musiclist_tracks("list".into(), tracks, 3, true),
                "readonly-snapshot" => MusicListDataSource::from_readonly_musiclist_tracks("list".into(), tracks, 3),
                _ => MusicListDataSource::from_playlist_tracks("list".into(), tracks, 3),
            };
            let row = world
                .spawn((
                    PooledMusicData(source.items[0].clone()),
                    PooledListItem { data_index: Some(0) },
                ))
                .id();
            let title = world
                .spawn((Text::new("Original"), PooledMusicTitle, ChildOf(row)))
                .id();
            world.entity_mut(row).insert(source);
            world.trigger(MusicMetadataUpdated(MusicMetadataUpdatedMsg {
                metas: vec![adopted.clone()],
                redirects: vec![MusicIdentityRedirect {
                    previous_id: old.id.clone(),
                    effective_id: adopted.id.clone(),
                }],
                ..Default::default()
            }));
            world.flush();
            assert!(
                world
                    .get::<MusicListDataSource>(row)
                    .unwrap()
                    .items
                    .iter()
                    .all(|item| item.music == adopted)
            );
            assert!(world.get::<NeedRebind>(row).is_some());
            world.run_system_once(pooled_music_rebind_system).unwrap();
            world.flush();
            assert_eq!(world.get::<Text>(title).unwrap().0, "Adopted");
            assert_eq!(
                world.get::<PooledMusicData>(row).unwrap().0.reference_music_id(),
                &old.id
            );
            {
                let source = world.get::<MusicListDataSource>(row).unwrap();
                assert_eq!(
                    source
                        .items
                        .iter()
                        .map(MusicListItem::reference_music_id)
                        .collect::<Vec<_>>(),
                    [&old.id, &adopted.id, &old.id]
                );
                let actual_entries: Vec<_> = source
                    .items
                    .iter()
                    .map(|item| {
                        if source_kind != "queue" {
                            &item.musiclist_track.as_ref().unwrap().entry_id
                        } else {
                            &item.playlist_track.as_ref().unwrap().entry_id
                        }
                    })
                    .collect();
                assert_eq!(actual_entries, entries.iter().collect::<Vec<_>>());
            }
            // Once the display follows the effective catalog, ordinary metadata still reaches both retained copies.
            adopted.title = "Refined adopted title".into();
            world.trigger(MusicMetadataUpdated(vec![adopted.clone()].into()));
            world.flush();
            assert!(
                world
                    .get::<MusicListDataSource>(row)
                    .unwrap()
                    .items
                    .iter()
                    .all(|item| item.music == adopted)
            );
            // A retained reference can later resolve independently again; prefer its own current metadata.
            let mut restored = old.clone();
            restored.title = "Retained original".into();
            world.trigger(MusicMetadataUpdated(vec![restored.clone()].into()));
            world.flush();
            let source = world.get::<MusicListDataSource>(row).unwrap();
            assert_eq!(source.items[0].music, restored);
            assert_eq!(source.items[1].music, adopted);
            assert_eq!(source.items[2].music, restored);
            assert_eq!(source.total_count, 3);
        }
    }

    #[test]
    fn music_artist_falls_back_to_artists_list() {
        let music = MusicMeta {
            artists: vec!["Aimer".to_string(), "泽野弘之".to_string()],
            ..Default::default()
        };

        assert_eq!(music_artist(&music), "Aimer; 泽野弘之");
    }

    fn test_entry_id(seed: &str) -> MusicListEntryId {
        let mut bytes = [0_u8; 16];
        for (index, byte) in format!("entry:{seed}").bytes().enumerate() {
            let primary = index % 16;
            let secondary = (index * 7 + 3) % 16;
            bytes[primary] = bytes[primary].wrapping_add(byte);
            bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        uuid::Uuid::from_bytes(bytes).into()
    }

    fn playlist_item(seed: &str, entry_seed: &str) -> MusicListItem {
        MusicListItem {
            music: MusicMeta {
                id: test_music_id(seed),
                title: format!("song-{seed}"),
                ..Default::default()
            },
            playlist_track: Some(PlaylistTrackBinding {
                live_source: None,
                playlist_id: "playlist-1".to_string(),
                entry_id: test_entry_id(entry_seed),
                music_id: test_music_id(seed),
            }),
            musiclist_track: None,
            unmaterialized_remote: false,
            remote_music_endpoint: None,
        }
    }

    #[tokio::test]
    async fn native_queue_search_rebind_click_preserves_duplicate_entry_identity() {
        // T2: actual pooled Bind -> row activation -> typed Invoke. A music id
        // shared by two entries cannot stand in for the selected queue entry.
        use bevy::ecs::system::RunSystemOnce;
        let mut app = home_search_play_app();
        app.init_resource::<PendingScrapeRequest>()
            .init_resource::<UiRedrawBurst>()
            .add_message::<RequestRedraw>();
        let target = crate::zone_test_support::target("zone");
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(target.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active { target: target.clone() },
            summaries: Vec::new(),
        });
        app.insert_resource(cache);
        let duplicate = MusicMeta {
            id: test_music_id("duplicate"),
            title: "Needle".into(),
            ..default()
        };
        let wanted = test_entry_id("second-duplicate");
        let entries = [
            (
                test_entry_id("hidden"),
                MusicMeta {
                    id: test_music_id("hidden"),
                    title: "Other".into(),
                    ..default()
                },
            ),
            (test_entry_id("first-duplicate"), duplicate.clone()),
            (wanted.clone(), duplicate),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (entry_id, music))| PlaylistTrackEntry {
            live_source: None,
            entry_id,
            music_id: music.id.clone(),
            music,
            sort_order: index as i64,
        })
        .collect();
        let mut source = MusicListDataSource::from_playlist_tracks("queue".into(), entries, 3);
        source.zone_queue = Some(lianyin_share::structs::zone_control::ZoneQueueRef {
            target: target.clone(),
            queue_id: "queue".into(),
        });
        let owner = app
            .world_mut()
            .spawn((source.clone(), MusicListFilter { query: "needle".into() }))
            .id();
        let row = app
            .world_mut()
            .spawn((
                ChildOf(owner),
                PooledMusicData(source.items[0].clone()),
                PooledListItem { data_index: Some(1) },
                NeedRebind { target_index: 1 },
            ))
            .id();
        app.world_mut().run_system_once(sync_music_list_projection).unwrap();
        app.world_mut().flush();
        app.world_mut().run_system_once(pooled_music_rebind_system).unwrap();
        app.world_mut().flush();
        assert_eq!(app.world().get::<MusicListDataSource>(owner).unwrap().items.len(), 3);
        assert_eq!(
            app.world()
                .get::<PooledMusicData>(row)
                .unwrap()
                .0
                .playlist_track
                .as_ref()
                .unwrap()
                .entry_id,
            wanted,
            "visible slot one must bind the second matching entry, leaving canonical entries intact"
        );
        app.world_mut().trigger(TapActivate { entity: row });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedRemoveTasks>().0);
        assert_eq!(tasks.len(), 1);
        let run = tasks.pop().unwrap().0.take().unwrap();
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.unwrap() else {
            panic!("ordered playback")
        };
        let Ivk::ControlZonePlayback(reply, params) = *request else {
            panic!("entry playback")
        };
        assert_eq!(params.target, target);
        assert!(matches!(params.command,
            lianyin_share::structs::zone_control::ZoneCommand::SelectEntry { queue_id, entry_id }
            if queue_id == "queue" && entry_id == wanted));
        reply
            .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                zone_id: params.target.zone_id,
            }))
            .unwrap();
        invocation.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn playlist_play_source_uses_clicked_binding_with_retained_deleted_list() {
        // T2: the real observer must retain the member target through AsyncTask -> Invoke.
        for route in [R_PLAYLISTS, R_PLAYLIST_DETAIL] {
            let mut app = App::new();
            app.add_plugins(MinimalPlugins)
                .add_plugins(TestNavigationPlugin::default())
                .init_resource::<CapturedRemoveTasks>()
                .init_resource::<ResLibraryDetailContext>()
                .add_observer(capture_remove_task)
                .add_observer(on_music_item_click);
            crate::router_setup::register_page_fixture(&mut app, route, |world, parent, _| {
                world.spawn((Node::default(), ChildOf(parent))).id()
            });
            crate::router_setup::push_page_fixture(app.world_mut(), route, PageArgs::from([("id", "queue")]));
            crate::router_setup::test_support::settle_navigation(&mut app);
            let mut cache = PlayerStateCache::default();
            cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone"),
                },
                summaries: Vec::new(),
            });
            app.insert_resource(cache);
            app.world_mut().spawn(UiPlaylistContainer {
                playlist_id: "deleted-queue".into(),
            });
            app.world_mut().spawn(UiPlaylistContainer {
                playlist_id: "queue".into(),
            });
            app.update();
            let requested = test_music_id("raw-member");
            let entry_id = test_entry_id("second-duplicate");
            let mut source = MusicListDataSource::from_playlist_tracks(
                "queue".into(),
                vec![PlaylistTrackEntry {
                    live_source: None,
                    music_id: requested.clone(),
                    entry_id: entry_id.clone(),
                    sort_order: 1,
                    music: MusicMeta {
                        id: test_music_id("adopted-display"),
                        title: "Adopted".into(),
                        ..default()
                    },
                }],
                1,
            );
            source.zone_queue = Some(lianyin_share::structs::zone_control::ZoneQueueRef {
                target: crate::zone_test_support::target("zone"),
                queue_id: "queue".into(),
            });
            let row = app.world_mut().spawn(PooledMusicData(source.items[0].clone())).id();
            app.world_mut().entity_mut(row).insert(source);
            app.world_mut().trigger(ui_widget::TapActivate { entity: row });
            app.world_mut().flush();
            let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedRemoveTasks>().0);
            assert_eq!(tasks.len(), 1);
            let run = tasks.pop().unwrap().0.take().unwrap();
            let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
            let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
            let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.unwrap() else {
                panic!("expected ordered playback request");
            };
            let Ivk::ControlZonePlayback(reply, params) = *request else {
                panic!("expected existing entry control invoke")
            };
            assert_eq!(params.target, crate::zone_test_support::target("zone"));
            assert!(matches!(params.command,
                lianyin_share::structs::zone_control::ZoneCommand::SelectEntry { queue_id, entry_id: actual }
                if queue_id == "queue" && actual == entry_id));
            reply
                .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                    zone_id: params.target.zone_id,
                }))
                .unwrap();
            invocation.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn library_detail_file_modified_play_descriptor_row_click_preserves_current_sort() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(TestNavigationPlugin::default())
            .init_resource::<CapturedRemoveTasks>()
            .add_observer(capture_remove_task)
            .add_observer(on_music_item_click);
        register_page_fixture(
            &mut app,
            R_LIBRARY_DETAIL,
            |world: &mut World, _parent: Entity, _params: &PageArgs| {
                world
                    .spawn(LibraryDetailCurrentSort {
                        sort_field: SortField::FileModified,
                        sort_order: SortOrder::Asc,
                    })
                    .id()
            },
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(
                R_LIBRARY_DETAIL,
                PageArgs::from([("lib_id", "local-library")]),
            ))
        })
        .expect("navigation resources")
        .expect("library detail route queues");
        app.world_mut().insert_resource(ResLibraryDetailContext {
            meta: Some(lianyin_share::structs::library::LibraryMeta {
                id: "local-library".to_string(),
                name: "Local library".to_string(),
                ..Default::default()
            }),
            endpoint_id: None,
        });
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        app.world_mut().insert_resource(cache);
        app.world_mut().spawn(LibraryDetailCurrentSort {
            sort_field: SortField::Artist,
            sort_order: SortOrder::Asc,
        });
        let music_id = test_music_id("file-modified-row");
        let row = app
            .world_mut()
            .spawn(PooledMusicData(MusicListItem {
                music: MusicMeta {
                    id: music_id.clone(),
                    title: "File modified row".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            }))
            .id();
        crate::router_setup::test_support::settle_navigation(&mut app);

        app.world_mut().trigger(ui_widget::TapActivate { entity: row });
        app.world_mut().flush();

        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedRemoveTasks>().0);
        let mut task = tasks.pop().expect("production row observer emits one play-music task");
        assert!(tasks.is_empty());
        let run = task.0.take().expect("play-music task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("play-music invoke is sent") else {
            panic!("expected ordered playback request");
        };
        let Ivk::LianYin(reply, params) = *request else {
            panic!("unexpected invoke");
        };
        let Some(QueueSourceDescriptor::Complete(CompleteSourceDescriptor::Library { sort, .. })) =
            params.source_descriptor
        else {
            panic!("local library row click must carry a complete source descriptor");
        };
        assert_eq!(sort.field, SortField::FileModified);
        assert_eq!(sort.order, SortOrder::Asc);
        reply
            .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                zone_id: params.guard.target.zone_id,
            }))
            .expect("reply play-music success");
        invocation
            .await
            .expect("play-music task does not panic")
            .expect("play-music task succeeds");
    }

    #[tokio::test]
    async fn album_row_click_with_empty_album_artist_emits_exact_complete_source() {
        // T2: App is required to exercise PageNavigationState state plus the production row observer -> AsyncTask -> Ivk boundary.
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(TestNavigationPlugin::default())
            .init_resource::<CapturedRemoveTasks>()
            .init_resource::<ResLibraryDetailContext>()
            .add_observer(capture_remove_task)
            .add_observer(on_music_item_click);
        register_page_fixture(
            &mut app,
            R_ALBUM_DETAIL,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(
                R_ALBUM_DETAIL,
                PageArgs::from([
                    ("name", "object-1"),
                    ("object_id", "object-1"),
                    ("display_name", "Shared Name"),
                    ("endpoint_id", "peer"),
                    ("album_artist", ""),
                ]),
            ))
        })
        .expect("navigation resources")
        .expect("album detail route queues");
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        app.world_mut().insert_resource(cache);
        let first_id = test_music_id("album-first-row");
        let selected_id = test_music_id("album-selected-row");
        let ordered_ids = vec![first_id.clone(), selected_id.clone()];
        let source = MusicListDataSource::from_metas(vec![
            MusicMeta {
                id: first_id,
                title: "Disc one".to_string(),
                ..Default::default()
            },
            MusicMeta {
                id: selected_id.clone(),
                title: "Disc two".to_string(),
                ..Default::default()
            },
        ]);
        let row = app
            .world_mut()
            .spawn(PooledMusicData(MusicListItem {
                music: MusicMeta {
                    id: selected_id.clone(),
                    title: "Disc two".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            }))
            .id();
        crate::router_setup::test_support::settle_navigation(&mut app);
        let owner = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .and_then(|frame| frame.instance())
            .expect("album page published");
        app.world_mut().entity_mut(owner).insert(source);
        app.world_mut().entity_mut(row).insert(ChildOf(owner));

        app.world_mut().trigger(ui_widget::TapActivate { entity: row });
        app.world_mut().flush();

        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedRemoveTasks>().0);
        let mut task = tasks.pop().expect("production album row observer emits one play task");
        assert!(tasks.is_empty());
        let run = task.0.take().expect("album row play task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("album row play invoke is sent") else {
            panic!("expected ordered playback request");
        };
        let Ivk::LianYin(reply, params) = *request else {
            panic!("unexpected invoke");
        };
        let LianYinInvoke {
            selection: _,
            music_id,
            guard,
            source_context,
            source_descriptor,
            remote_context,
        } = params;
        assert_eq!(music_id, selected_id);
        let zone_id = guard.target.zone_id;
        assert_eq!(zone_id, "zone-a");
        assert!(remote_context.is_none());
        let PlaySourceContext::Album { album_name, music_ids } = source_context else {
            panic!("album row play must keep the album source context");
        };
        assert_eq!(album_name, "Shared Name");
        assert_eq!(music_ids, ordered_ids);
        let Some(QueueSourceDescriptor::Complete(CompleteSourceDescriptor::Album {
            catalog,
            album_name,
            album_artist,
            sort,
            visible_music_ids_hint,
        })) = source_descriptor
        else {
            panic!("album row play must carry a complete album source descriptor");
        };
        let catalog = catalog.expect("album object");
        assert_eq!(catalog.object_id, "object-1");
        assert_eq!(catalog.scope.endpoint_id.as_deref(), Some("peer"));
        assert_eq!(album_name, "Shared Name");
        assert_eq!(album_artist.as_deref(), Some(""));
        assert_eq!(sort.field, SortField::Album);
        assert_eq!(sort.order, SortOrder::Asc);
        assert_eq!(visible_music_ids_hint, ordered_ids);

        reply
            .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                zone_id,
            }))
            .expect("reply album row play success");
        invocation
            .await
            .expect("album row play task does not panic")
            .expect("album row play task succeeds");
    }

    #[test]
    fn playlist_rows_require_entry_id_for_playing_highlight() {
        let item = playlist_item("duplicate-song", "entry-a");

        assert!(!is_pooled_item_playing(
            &item,
            Some(&test_music_id("duplicate-song")),
            None,
        ));
        assert!(is_pooled_item_playing(
            &item,
            Some(&test_music_id("duplicate-song")),
            Some(&test_entry_id("entry-a")),
        ));
        assert!(!is_pooled_item_playing(
            &item,
            Some(&test_music_id("duplicate-song")),
            Some(&test_entry_id("entry-b")),
        ));
    }

    #[test]
    fn playlist_drag_handle_does_not_enable_row_wide_drag() {
        let playlist_item = playlist_item("drag-song", "entry-a");
        let normal_item = MusicListItem {
            music: MusicMeta {
                id: test_music_id("normal-song"),
                ..Default::default()
            },
            playlist_track: None,
            musiclist_track: None,
            unmaterialized_remote: false,
            remote_music_endpoint: None,
        };

        let handle = playlist_drag_handle_binding(3, &playlist_item);
        assert_eq!(handle.playlist_id.as_deref(), Some("playlist-1"));
        assert_eq!(handle.entry_id, Some(test_entry_id("entry-a")));
        assert_eq!(handle.data_index, 3);

        let normal_handle = playlist_drag_handle_binding(4, &normal_item);
        assert!(normal_handle.playlist_id.is_none());
        assert!(normal_handle.entry_id.is_none());
    }

    #[test]
    fn search_playlist_add_ui_remote_unmaterialized_search_row_shows_menu_for_queue_action() {
        let music_id = test_music_id("remote-search-result");
        let data_source = MusicListDataSource::from_search_metas(
            vec![MusicMeta {
                id: music_id.clone(),
                ..default()
            }],
            Some("endpoint-a".into()),
        );
        let item = data_source
            .items
            .first()
            .expect("remote search result should be projected");

        assert!(item.unmaterialized_remote);
        assert_eq!(data_source.cover_endpoint_id.as_deref(), Some("endpoint-a"));
        assert_eq!(item.remote_music_endpoint.as_deref(), Some("endpoint-a"));
        assert_eq!(
            music_item_menu_slot_display(item),
            Display::Flex,
            "an active remote search row exposes the Queue action menu"
        );
        let mut missing_source = item.clone();
        missing_source.remote_music_endpoint = None;
        assert_eq!(music_item_menu_slot_display(&missing_source), Display::None);
    }

    #[test]
    fn music_item_menu_source_matrix_keeps_local_and_materialized_actions() {
        let local = MusicListDataSource::from_search_metas(
            vec![MusicMeta {
                id: test_music_id("local-search"),
                ..default()
            }],
            None,
        );
        let materialized = MusicListDataSource::from_metas(vec![MusicMeta {
            id: test_music_id("materialized-snapshot"),
            ..default()
        }]);
        let queue = MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![PlaylistTrackEntry {
                live_source: None,
                entry_id: test_entry_id("queue-entry"),
                sort_order: 0,
                music_id: test_music_id("queue-song"),
                music: MusicMeta {
                    id: test_music_id("queue-song"),
                    ..default()
                },
            }],
            1,
        );

        for source in [&local, &materialized, &queue] {
            let item = source.items.first().expect("representative row exists");
            assert!(!item.unmaterialized_remote);
            assert_eq!(music_item_menu_slot_display(item), Display::Flex);
        }
    }

    #[test]
    fn playlist_row_action_slot_visibility_follows_playlist_track_presence() {
        let playlist_item = playlist_item("drag-song", "entry-a");
        let normal_item = MusicListItem {
            music: MusicMeta {
                id: test_music_id("normal-song"),
                ..Default::default()
            },
            playlist_track: None,
            musiclist_track: None,
            unmaterialized_remote: false,
            remote_music_endpoint: None,
        };

        assert_eq!(playlist_row_action_slot_display(&playlist_item), Display::Flex);
        assert_eq!(playlist_row_action_slot_display(&normal_item), Display::None);
        let readonly = MusicListItem {
            musiclist_track: Some(MusiclistTrackBinding {
                musiclist_id: "snapshot".into(),
                entry_id: test_entry_id("readonly-entry"),
                music_id: test_music_id("normal-song"),
                allow_move: false,
                allow_remove: false,
            }),
            ..normal_item
        };
        assert_eq!(playlist_row_action_slot_display(&readonly), Display::None);
    }

    #[test]
    fn music_item_menu_row_actions_have_only_menu_slot() {
        let queue = playlist_item("queue-song", "queue-entry");
        let musiclist = MusicListItem {
            music: MusicMeta {
                id: test_music_id("musiclist-song"),
                ..default()
            },
            musiclist_track: Some(MusiclistTrackBinding {
                musiclist_id: "owner:Roadtrip".to_string(),
                entry_id: test_entry_id("musiclist-entry"),
                music_id: test_music_id("musiclist-song"),
                allow_move: true,
                allow_remove: true,
            }),
            ..default()
        };

        for item in [&queue, &musiclist] {
            let mut app = App::new();
            app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy_resvg::prelude::SvgPlugin));
            let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
            app.world_mut()
                .spawn(create_pooled_music_item(0, item, MUSIC_ITEM_GAP, &icons));
            let actions = app
                .world_mut()
                .query_filtered::<Entity, With<PooledMusicActionsBar>>()
                .single(app.world())
                .expect("pooled row contains one actions bar");
            let children = app
                .world()
                .get::<Children>(actions)
                .expect("actions bar has direct action slots");

            assert_eq!(children.len(), 1);
            assert!(app.world().get::<PooledMusicMenuActionSlot>(children[0]).is_some());
        }
    }

    // T1: a single production system exercises Node change detection and child visibility.
    #[test]
    fn action_bar_tracks_slots_without_rewriting_unchanged_display() {
        let mut world = World::new();
        let slot = world
            .spawn((
                PooledMusicMenuActionSlot,
                Node {
                    display: Display::None,
                    ..default()
                },
            ))
            .id();
        let bar = world
            .spawn((PooledMusicActionsBar, Node::default()))
            .add_child(slot)
            .id();
        let mut schedule = Schedule::default();
        schedule.add_systems(sync_music_action_bar_display);
        schedule.run(&mut world);
        assert_eq!(world.get::<Node>(bar).unwrap().display, Display::None);
        world.clear_trackers();
        schedule.run(&mut world);
        assert!(!world.entity(bar).get_ref::<Node>().unwrap().is_changed());
        world.get_mut::<Node>(slot).unwrap().display = Display::Flex;
        schedule.run(&mut world);
        assert_eq!(world.get::<Node>(bar).unwrap().display, Display::Flex);
        world.get_mut::<Node>(slot).unwrap().display = Display::None;
        schedule.run(&mut world);
        assert_eq!(world.get::<Node>(bar).unwrap().display, Display::None);
    }

    #[test]
    fn remembered_queue_row_is_visual_only_and_uses_entry_identity() {
        let remembered = playlist_item("same-song", "remembered");
        let duplicate = playlist_item("same-song", "another-entry");
        let source = MusicListDataSource {
            remembered_entry: Some(test_entry_id("remembered")),
            ..default()
        };
        assert!(is_remembered_item(&remembered, Some(&source), None));
        assert!(!is_remembered_item(&duplicate, Some(&source), None));
        assert!(!is_remembered_item(
            &remembered,
            Some(&source),
            Some(&remembered.playlist_track.as_ref().unwrap().playlist_id)
        ));
        let mut world = World::new();
        world.insert_resource(CurrentPlayingTrack(None));
        world.insert_resource(CurrentPlayingPlaylistEntry(None));
        let owner = world.spawn(source).id();
        let row = world
            .spawn((
                ChildOf(owner),
                PooledMusicData(remembered),
                ClassList::new("ordinary-catalog-track"),
            ))
            .id();
        let mut schedule = Schedule::default();
        schedule.add_systems(update_playing_highlight);
        schedule.run(&mut world);
        assert!(world.get::<ClassList>(row).unwrap().contains("is-remembered"));
        assert!(world.resource::<CurrentPlayingTrack>().0.is_none());
        assert!(world.resource::<CurrentPlayingPlaylistEntry>().0.is_none());
        world.clear_trackers();
        world.resource_mut::<CurrentPlayingTrack>().0 = Some(test_music_id("unrelated"));
        schedule.run(&mut world);
        assert!(!world.entity(row).get_ref::<ClassList>().unwrap().is_changed());
    }

    #[test]
    fn playing_highlight_leaves_unaffected_rows_unchanged() {
        let mut world = World::new();
        world.insert_resource(CurrentPlayingTrack(None));
        let row = world
            .spawn((
                PooledMusicData(MusicListItem {
                    music: MusicMeta {
                        id: test_music_id("row"),
                        ..default()
                    },
                    ..default()
                }),
                ClassList::new("ordinary-catalog-track"),
            ))
            .id();
        let mut schedule = Schedule::default();
        schedule.add_systems(update_playing_highlight);
        schedule.run(&mut world);
        world.clear_trackers();
        world.resource_mut::<CurrentPlayingTrack>().0 = Some(test_music_id("another-row"));
        schedule.run(&mut world);
        assert!(!world.entity(row).get_ref::<ClassList>().unwrap().is_changed());
        world.resource_mut::<CurrentPlayingTrack>().0 = Some(test_music_id("row"));
        schedule.run(&mut world);
        assert!(world.get::<ClassList>(row).unwrap().contains("is-playing"));
        assert!(world.entity(row).get_ref::<ClassList>().unwrap().is_changed());
    }

    #[test]
    fn playing_highlight_does_not_overwrite_same_frame_row_rebind() {
        let old = MusicMeta {
            id: test_music_id("old-remote-row"),
            origin_type: "Remote".into(),
            ..default()
        };
        let next = MusicMeta {
            id: test_music_id("new-remote-row"),
            title: "New remote row".into(),
            origin_type: "Remote".into(),
            ..default()
        };
        let mut app = App::new();
        app.add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .init_resource::<PendingScrapeRequest>()
            .insert_resource(CurrentPlayingTrack(Some(next.id.clone())))
            // T2: force the legal ordering that used to enqueue stale row colors last.
            // Both production systems see the old binding until their Commands apply.
            .add_systems(
                Update,
                (
                    pooled_music_rebind_system.in_set(ui_widget::PooledListSystems::Bind),
                    update_playing_highlight,
                )
                    .chain_ignore_deferred(),
            );
        let title = app.world_mut().spawn((PooledMusicTitle, Text::new("Old row"))).id();
        let row = app
            .world_mut()
            .spawn((
                MusicListDataSource::from_metas(vec![next.clone()]),
                ClassList::new("ordinary-catalog-track"),
                PooledMusicData(MusicListItem {
                    music: old,
                    ..default()
                }),
                NeedRebind { target_index: 0 },
            ))
            .add_child(title)
            .id();
        app.update();
        assert_eq!(app.world().get::<PooledMusicData>(row).unwrap().0.music.id, next.id);
        assert_eq!(app.world().get::<Text>(title).unwrap().as_str(), "New remote row");
        assert!(app.world().get::<ThemeTextColor>(title).is_none());
        assert!(app.world().get::<ClassList>(row).unwrap().contains("is-accented"));
        assert!(app.world().get::<ClassList>(row).unwrap().contains("is-playing"));

        app.world_mut().resource_mut::<CurrentPlayingTrack>().0 = None;
        app.update();
        assert!(app.world().get::<ThemeTextColor>(title).is_none());
        assert!(app.world().get::<ClassList>(row).unwrap().contains("is-remote"));
        assert!(!app.world().get::<ClassList>(row).unwrap().contains("is-accented"));
        assert!(!app.world().get::<ClassList>(row).unwrap().contains("is-playing"));
    }

    #[test]
    fn ui_perf_lists_rebind_preserves_loaded_cover_until_its_hash_changes() {
        // T1: the real rebind system preserves a loaded image across metadata
        // updates and different tracks sharing the same content hash.
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<Messages<RequestRedraw>>();
        world.init_resource::<UiRedrawBurst>();
        world.init_resource::<PendingScrapeRequest>();
        let mut images = Assets::<Image>::default();
        let image = images.add(Image::default());
        let row = world
            .spawn((
                MusicListDataSource::from_metas(vec![MusicMeta {
                    title: "Updated title".into(),
                    cover_hash: "same-cover".into(),
                    duration_ms: 1000,
                    ..default()
                }]),
                PooledMusicData(MusicListItem::default()),
                NeedRebind { target_index: 0 },
            ))
            .id();
        let title = world
            .spawn((PooledMusicTitle, Text::new("Old title"), ChildOf(row)))
            .id();
        let cover = world
            .spawn((
                ImageNode {
                    image: image.clone(),
                    ..default()
                },
                PooledMusicCover {
                    music_id: world.get::<MusicListDataSource>(row).unwrap().items[0].music.id.clone(),
                    cover_hash: "same-cover".into(),
                    load: CoverLoad::Settled,
                    retired: None,
                },
                ChildOf(row),
            ))
            .id();
        world.clear_trackers();

        world.run_system_once(pooled_music_rebind_system).unwrap();
        assert_eq!(world.get::<Text>(title).unwrap().as_str(), "Updated title");
        assert_eq!(world.get::<ImageNode>(cover).unwrap().image, image);
        assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().load, CoverLoad::Settled);
        assert!(!world.entity(cover).get_ref::<ImageNode>().unwrap().is_changed());

        let next_music_id = MusicId::new();
        world.get_mut::<MusicListDataSource>(row).unwrap().items[0].music.id = next_music_id.clone();
        world.entity_mut(row).insert(NeedRebind { target_index: 0 });
        world.run_system_once(pooled_music_rebind_system).unwrap();
        assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().music_id, next_music_id);
        assert_eq!(world.get::<ImageNode>(cover).unwrap().image, image);
        assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().load, CoverLoad::Settled);
        assert!(!world.entity(cover).get_ref::<ImageNode>().unwrap().is_changed());

        world.get_mut::<MusicListDataSource>(row).unwrap().items[0]
            .music
            .cover_hash = "new-cover".into();
        world.entity_mut(row).insert(NeedRebind { target_index: 0 });
        world.run_system_once(pooled_music_rebind_system).unwrap();
        assert_eq!(world.get::<ImageNode>(cover).unwrap().image, Handle::default());
        assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().load, CoverLoad::Local);
        let retired = world.get::<PooledMusicCover>(cover).unwrap().retired.as_ref().unwrap();
        assert_eq!(retired.hash, "same-cover");
        assert_eq!(retired.image, image);
    }

    #[tokio::test]
    async fn ui_perf_lists_rebind_retries_settled_cover_for_another_track_with_same_hash() {
        // T2: failure settlement -> real rebind -> request -> image installation.
        // Only another consumer's disk pixels are injected; no real files or network.
        use super::super::cover_images::{CoverImages, collect_cover_loads};
        use bevy::ecs::system::RunSystemOnce;

        let mut world = World::new();
        world.init_resource::<Messages<RequestRedraw>>();
        world.init_resource::<UiRedrawBurst>();
        world.init_resource::<PendingScrapeRequest>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<CoverLoadChannel>();
        world.init_resource::<CoverImages>();
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(4);
        let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        let runtime = tokio::runtime::Handle::current();
        world.insert_resource(ResourceClientCtx {
            invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.clone(),
        });
        world.add_observer(on_remote_covers_downloaded);
        let hash = "recovered-cover";
        let row = world
            .spawn((
                MusicListDataSource::from_metas(vec![MusicMeta {
                    id: MusicId::new(),
                    cover_hash: hash.into(),
                    ..default()
                }]),
                PooledMusicData(MusicListItem::default()),
                NeedRebind { target_index: 0 },
            ))
            .id();
        let cover = world
            .spawn((
                ImageNode::default(),
                PooledMusicCover {
                    music_id: MusicId::new(),
                    cover_hash: hash.into(),
                    load: CoverLoad::Local,
                    retired: None,
                },
                InheritedVisibility::VISIBLE,
                ChildOf(row),
            ))
            .id();
        world
            .resource_mut::<CoverLoadChannel>()
            .remote_pending
            .insert(hash.into(), Instant::now());
        world.trigger(RemoteCoversDownloaded(
            lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                settled_hashes: vec![hash.into()],
                ..default()
            },
        ));
        world.run_system_once(pooled_music_rebind_system).unwrap();

        // A different visible consumer has since acquired this same cover.
        let other = world.spawn_empty().id();
        let (sender, receiver) = crossbeam_channel::unbounded();
        world
            .resource_mut::<CoverImages>()
            .request_with_load(hash, other, &sender, &runtime, || {
                Some(image::DynamicImage::new_rgba8(2, 3))
            });
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        while receiver.is_empty() {
            world.run_system_cached(collect_cover_loads).unwrap();
            assert!(Instant::now() < deadline, "cover worker did not complete");
            std::thread::yield_now();
        }
        let recovered = receiver.try_recv().unwrap().image.unwrap();
        world.run_system_once(spawn_cover_load_tasks).unwrap();
        world.run_system_once(handle_cover_load_results).unwrap();
        assert_eq!(world.get::<ImageNode>(cover).unwrap().image, recovered.image);
    }

    #[test]
    fn pooled_music_rebind_requests_redraw_after_binding() {
        let mut app = App::new();
        app.add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .init_resource::<PendingScrapeRequest>()
            .add_systems(Update, pooled_music_rebind_system);

        app.world_mut().spawn((
            MusicListDataSource::from_metas(vec![MusicMeta {
                title: "rebinding-song".to_string(),
                ..default()
            }]),
            PooledMusicData(MusicListItem::default()),
            NeedRebind { target_index: 0 },
        ));
        app.update();

        let mut reader = app.world_mut().resource_mut::<Messages<RequestRedraw>>().get_cursor();
        let redraw_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();

        assert_eq!(redraw_count, 1);
    }

    #[tokio::test]
    async fn music_item_menu_queue_remove_uses_existing_queue_owner() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TestNavigationPlugin, MusicItemMenuPlugin))
            .insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<PlaylistDragState>()
            .init_resource::<CapturedRemoveTasks>()
            .init_resource::<CapturedRemoveRefreshes>()
            .add_observer(capture_remove_task)
            .add_observer(capture_remove_refresh)
            .add_observer(on_music_item_remove_requested);
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("zone-a").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a"),
            },
            summaries: vec![],
        });
        app.insert_resource(cache);
        let other = app
            .world_mut()
            .spawn(test_playlist_current_sort("playlist-other", None))
            .id();
        register_page_fixture(&mut app, R_PLAYER, |world: &mut World, _: Entity, _: &PageArgs| {
            world.spawn_empty().id()
        });
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_PLAYER, PageArgs::from([("id", "playlist-1")])))
        })
        .unwrap()
        .unwrap();
        crate::router_setup::test_support::settle_navigation(&mut app);
        let owner = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        let host = owner;
        let owner = app
            .world_mut()
            .spawn((
                ChildOf(host),
                crate::ui::view::playlist::surface::QueueSurfaceOwner {
                    host_page: host,
                    selection: crate::ui::view::playlist::surface::QueueSurfaceSelection::FollowZoneBrowse,
                },
            ))
            .id();
        assert_ne!(owner, host);
        app.world_mut().entity_mut(owner).insert((
            test_playlist_current_sort("playlist-1", None),
            PlaylistPageSourceContext {
                source_target: crate::zone_test_support::target("zone-a"),
                queue_id: "playlist-1".into(),
                authority_revision: 1,
            },
            MusicListDataSource::default(),
        ));
        let entry_id = test_entry_id("menu-entry");
        let row = app
            .world_mut()
            .spawn((
                ChildOf(owner),
                PooledMusicData(MusicListItem {
                    music: MusicMeta {
                        id: test_music_id("menu-song"),
                        ..default()
                    },
                    playlist_track: Some(PlaylistTrackBinding {
                        live_source: None,
                        playlist_id: "playlist-1".to_string(),
                        entry_id: entry_id.clone(),
                        music_id: test_music_id("menu-song"),
                    }),
                    ..default()
                }),
            ))
            .id();
        let item = app.world().get::<PooledMusicData>(row).unwrap().0.clone();
        let mut source = MusicListDataSource::default();
        source.items.push(item);
        source.zone_queue = Some(lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "playlist-1".into(),
        });
        app.world_mut().entity_mut(owner).insert(source);
        let button = app.world_mut().spawn((MusicItemMenuButton, ChildOf(row))).id();
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        let action = app
            .world_mut()
            .query_filtered::<Entity, With<RemoveMusicItemAction>>()
            .single(app.world())
            .expect("queue menu creates one remove action");
        app.world_mut().trigger(Activate { entity: action });
        app.world_mut().flush();

        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedRemoveTasks>().0);
        let mut task = tasks.pop().expect("menu queue remove emits one invoke task");
        assert!(tasks.is_empty());
        let run = task.0.take().expect("remove task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::RemovePlaylistTrack(reply, params) = ivk_rx.recv().await.expect("queue remove invoke is sent") else {
            panic!("unexpected menu remove invoke");
        };
        assert_eq!(params.zone_target, crate::zone_test_support::target("zone-a"));
        assert!(params.remote.is_none());
        assert_eq!(params.playlist_id, "playlist-1");
        assert_eq!(params.entry_id, entry_id);
        assert!(
            !app.world()
                .get::<PlaylistCurrentSort>(owner)
                .expect("matching queue owner remains")
                .write_gate
                .is_ready()
        );
        assert!(
            app.world()
                .get::<PlaylistCurrentSort>(other)
                .expect("unrelated queue owner remains")
                .write_gate
                .is_ready()
        );
        reply
            .send(Err(anyhow::anyhow!("queue_working_order_not_ready")))
            .expect("reply remove failure");
        let mut cq = invocation
            .await
            .expect("remove task does not panic")
            .expect("remove task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();
        let refreshes = &app.world().resource::<CapturedRemoveRefreshes>().0;
        assert_eq!(refreshes.len(), 1);
        assert_eq!(refreshes[0].operation_warning_key, Some("playlist-remove-pending"));
    }

    #[tokio::test]
    async fn playlist_entry_remove_success_refreshes_authority_before_drag() {
        run_queue_deletion_entry_outcome(Default::default(), None).await;
    }

    #[tokio::test]
    async fn queue_deletion_entry_partial_and_superseded_results_refresh_truthfully() {
        use lianyin_share::structs::invoke::{QueueDeletionOutcome, QueueMutationIssue, QueueMutationIssueKind};
        for superseded in [false, true] {
            run_queue_deletion_entry_outcome(
                QueueDeletionOutcome {
                    issues: vec![QueueMutationIssue {
                        kind: QueueMutationIssueKind::PlaybackHandoff,
                        zone_id: Some("zone-a".into()),
                        reason: "fixture cleanup unproven".into(),
                    }],
                    superseded_zones: if superseded { vec!["zone-a".into()] } else { vec![] },
                    ..Default::default()
                },
                Some("playlist-remove-incomplete"),
            )
            .await;
        }
        run_queue_deletion_entry_outcome(
            QueueDeletionOutcome {
                issues: vec![],
                superseded_zones: vec!["zone-a".into()],
                ..Default::default()
            },
            None,
        )
        .await;
    }

    async fn run_queue_deletion_entry_outcome(
        outcome: lianyin_share::structs::invoke::QueueDeletionOutcome,
        warning: Option<&'static str>,
    ) {
        fn authority_guard(epoch: u64) -> PlaylistMoveAuthorityGuard {
            PlaylistMoveAuthorityGuard {
                queue_id: "playlist-1".to_string(),
                working_order_epoch: epoch,
                authority_revision: 11,
                order_mode: PlaybackOrderMode::Sequential,
                working_state: WorkingOrderAuthorityState::Ready,
                current_base_kind: WorkingBaseKind::DefaultBaseline,
                shuffle_base_kind: None,
            }
        }

        fn zone_info() -> ZoneInfo {
            ZoneInfo {
                id: "zone-a".to_string(),
                name: "Zone A".to_string(),
                playback_state: lianyin_share::structs::player_state::PlaybackState::Stopped,
                current_track: None,
                volume: 1.0,
                devices: Vec::new(),
                output_device_names: Default::default(),
                sort_order: 0,
            }
        }

        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(TestNavigationPlugin::default())
            .add_plugins(PlaylistViewPlugin)
            .init_resource::<PlayerStateCache>()
            .init_resource::<CapturedRemoveTasks>()
            .init_resource::<CapturedRemoveRefreshes>()
            .add_observer(capture_remove_task)
            .add_observer(capture_remove_refresh)
            .add_observer(on_music_item_remove_requested);
        register_page_fixture(
            &mut app,
            R_PLAYLIST_DETAIL,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(
                R_PLAYLIST_DETAIL,
                PageArgs::from([("id", "playlist-1"), ("visit", "earlier")]),
            ))
        })
        .expect("navigation resources")
        .expect("playlist detail route queues");

        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        cache.apply_current_zone_changed(&zone_info());
        cache.apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_control_authority_revision(1)
                .with_music_list_id("playlist-1".to_string())
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: test_entry_id("moved"),
                }),
        );
        app.world_mut()
            .insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache));
        app.world_mut().insert_resource(cache);
        crate::router_setup::test_support::settle_navigation(&mut app);

        let mut hidden = test_playlist_current_sort_with_authority("playlist-1", authority_guard(7));
        let hidden_generation = hidden.write_gate.begin_mutation().unwrap();
        assert!(hidden.write_gate.block_mutation(hidden_generation));
        let hidden_owner = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        app.world_mut()
            .entity_mut(hidden_owner)
            .insert((hidden, MusicListDataSource::default()));
        app.world_mut().spawn(ChildOf(hidden_owner));
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", "playlist-1")])))
        })
        .unwrap()
        .unwrap();
        crate::router_setup::test_support::settle_navigation(&mut app);
        let container = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        assert_ne!(container, hidden_owner);
        app.world_mut()
            .entity_mut(container)
            .insert(crate::ui::view::playlist::PlaylistPageSourceContext {
                source_target: crate::zone_test_support::target("zone-a"),
                queue_id: "playlist-1".into(),
                authority_revision: 1,
            });
        app.world_mut()
            .entity_mut(container)
            .insert(test_playlist_current_sort_with_authority(
                "playlist-1",
                authority_guard(7),
            ));
        app.world_mut()
            .entity_mut(container)
            .insert(MusicListDataSource::from_playlist_tracks(
                "playlist-1".to_string(),
                vec![
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: test_entry_id("deleted"),
                        sort_order: 0,
                        music_id: playlist_item("deleted", "deleted").music.id.clone(),
                        music: playlist_item("deleted", "deleted").music,
                    },
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: test_entry_id("moved"),
                        sort_order: 1,
                        music_id: playlist_item("moved", "moved").music.id.clone(),
                        music: playlist_item("moved", "moved").music,
                    },
                ],
                2,
            ));
        app.world_mut().spawn((
            UiPlaylistContainer {
                playlist_id: "playlist-1".to_string(),
            },
            ui_widget::PooledListBundle::new(2, MUSIC_ITEM_HEIGHT, MUSIC_ITEM_GAP),
            crate::ui::view::playlist::PlaylistListOwner(container),
            ChildOf(container),
        ));
        app.world_mut()
            .entity_mut(container)
            .insert(crate::ui::view::playlist::surface::QueueSurfaceOwner {
                host_page: container,
                selection: crate::ui::view::playlist::surface::QueueSurfaceSelection::PinnedQueue("playlist-1".into()),
            });
        app.world_mut()
            .get_mut::<MusicListDataSource>(container)
            .unwrap()
            .zone_queue = Some(lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "playlist-1".into(),
        });
        app.world_mut().trigger(RemoveMusicItemRequested(MusicItemMenuTarget {
            music_id: test_music_id("deleted"),
            remove: Some(MusicItemRemoveTarget::Queue {
                container: Some(container),
                queue: lianyin_share::structs::zone_control::ZoneQueueRef {
                    target: crate::zone_test_support::target("zone-a"),
                    queue_id: "playlist-1".into(),
                },
                entry_id: test_entry_id("deleted"),
            }),
            can_add_to_musiclist: true,
        }));
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedRemoveTasks>().0);
        let mut remove_task = tasks.pop().expect("production remove observer emits one task");
        assert!(tasks.is_empty());
        let run = remove_task.0.take().expect("remove task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::RemovePlaylistTrack(reply, params) = ivk_rx.recv().await.expect("remove invoke is sent") else {
            panic!("unexpected remove invoke");
        };
        assert_eq!(params.playlist_id, "playlist-1");
        assert_eq!(params.entry_id, test_entry_id("deleted"));
        use lianyin_share::structs::zone_control::*;
        reply
            .send(Ok(ZoneQueueEditOutcome {
                source_sharing: None,
                receipt: ZoneQueueEditReceipt {
                    queue: ZoneQueueRef {
                        target: params.zone_target,
                        queue_id: params.playlist_id,
                    },
                    operation_id: ZoneEditOperationId {
                        session: ZoneInputSession {
                            host_runtime_epoch: uuid::Uuid::from_u128(1),
                            session_id: uuid::Uuid::from_u128(2),
                            membership_id: uuid::Uuid::from_u128(3),
                        },
                        sequence: 1,
                    },
                    result: Ok(ZoneQueueEditCommit {
                        inserted_entries: Vec::new(),
                        version: (!outcome.queue_deleted).then_some(ZoneQueueReadVersion {
                            baseline_revision: 2,
                            working_order: None,
                        }),
                        changed: true,
                    }),
                },
                issues: outcome.issues,
                superseded_zones: outcome.superseded_zones,
            }))
            .expect("reply committed deletion outcome");
        let mut remove_cq = invocation
            .await
            .expect("remove task does not panic")
            .expect("remove task returns a command queue");
        remove_cq.apply(app.world_mut());
        app.world_mut().flush();

        assert_eq!(
            app.world()
                .get::<MusicListDataSource>(container)
                .expect("playlist fixture owns its source")
                .items
                .iter()
                .map(|item| item.music.id.clone())
                .collect::<Vec<_>>(),
            vec![test_music_id("moved")],
            "remove success applies the production local projection"
        );
        let refreshes = app.world().resource::<CapturedRemoveRefreshes>();
        assert_eq!(refreshes.0.len(), 1);
        assert_eq!(refreshes.0[0].operation_warning_key, warning);
        let mutation = refreshes.0[0].mutation_generation;
        assert!(
            app.world()
                .get::<PlaylistCurrentSort>(container)
                .expect("remove owner remains")
                .write_gate
                .accepts_refresh(mutation)
        );

        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedRemoveTasks>().0);
        let mut refresh_task = tasks.pop().expect("remove success emits one canonical refresh task");
        assert!(tasks.is_empty());
        let run = refresh_task.0.take().expect("refresh task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(2);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::GetPlaylistTracks(reply, params) = ivk_rx.recv().await.expect("canonical refresh is sent") else {
            panic!("unexpected canonical refresh invoke");
        };
        assert_eq!(params.playlist_id, "playlist-1");
        let refreshed_guard = authority_guard(8);
        reply
            .send(Ok(GetPlaylistTracksReturn {
                items: vec![
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: test_entry_id("moved"),
                        sort_order: 0,
                        music_id: playlist_item("moved", "moved").music.id.clone(),
                        music: playlist_item("moved", "moved").music,
                    },
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: test_entry_id("target"),
                        sort_order: 1,
                        music_id: playlist_item("target", "target").music.id.clone(),
                        music: playlist_item("target", "target").music,
                    },
                ],
                total: 2,
                has_more: false,
                resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                working_order: Some(QueueWorkingOrderSummary {
                    queue_id: "playlist-1".to_string(),
                    current_epoch: Some(8),
                    ..Default::default()
                }),
                queue_playback_state: None,
                editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                    guard: refreshed_guard.clone(),
                }),
            }))
            .expect("reply canonical authority epoch");
        let Ivk::GetPlayerState(reply, params) = ivk_rx.recv().await.expect("canonical player state is sent") else {
            panic!("unexpected player state invoke");
        };
        assert_eq!(params.zone_id, "zone-a");
        reply
            .send(Ok(PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_control_authority_revision(1)
                .with_music_list_id("playlist-1".to_string())
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: test_entry_id("moved"),
                })))
            .expect("reply canonical player state");
        let mut refresh_cq = invocation
            .await
            .expect("refresh task does not panic")
            .expect("refresh task returns a command queue");
        refresh_cq.apply(app.world_mut());
        app.world_mut().flush();

        let moved_row = app
            .world_mut()
            .spawn((
                PooledMusicData(playlist_item("moved", "moved")),
                PooledListItem { data_index: Some(0) },
                ChildOf(container),
            ))
            .id();
        let target_row = app
            .world_mut()
            .spawn((
                PooledMusicData(playlist_item("target", "target")),
                PooledListItem { data_index: Some(1) },
                ChildOf(container),
            ))
            .id();
        let handle = app
            .world_mut()
            .spawn((
                PooledPlaylistDragHandle {
                    playlist_id: Some("playlist-1".to_string()),
                    entry_id: Some(test_entry_id("moved")),
                    data_index: 0,
                },
                ChildOf(moved_row),
            ))
            .id();
        let camera = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(PointerDragStart {
            pointer: Pointer::new(
                PointerId::Mouse,
                Location {
                    target: NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            ),
            entity: handle,
            button: PointerButton::Primary,
            hit: HitData::new(camera, 0.0, None, None),
        });
        app.world_mut().trigger(PointerDragDrop {
            pointer: Pointer::new(
                PointerId::Mouse,
                Location {
                    target: NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            ),
            entity: target_row,
            button: PointerButton::Primary,
            dropped: moved_row,
            hit: HitData::new(camera, 0.0, None, None),
        });
        app.world_mut().flush();

        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedRemoveTasks>().0);
        let mut drag_task = tasks.pop().expect("production drag submits after canonical refresh");
        assert!(tasks.is_empty());
        let run = drag_task.0.take().expect("drag task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::MovePlaylistEntry(reply, params) = ivk_rx.recv().await.expect("move invoke is sent") else {
            panic!("unexpected move invoke");
        };
        assert_eq!(params.authority_guard, refreshed_guard);
        assert_eq!(params.zone_target, crate::zone_test_support::target("zone-a"));
        assert!(params.remote.is_none());

        reply
            .send(Ok(ZoneQueueEditOutcome {
                source_sharing: None,
                receipt: ZoneQueueEditReceipt {
                    queue: ZoneQueueRef {
                        target: params.zone_target,
                        queue_id: params.queue_id,
                    },
                    operation_id: ZoneEditOperationId {
                        session: ZoneInputSession {
                            host_runtime_epoch: uuid::Uuid::from_u128(1),
                            session_id: uuid::Uuid::from_u128(2),
                            membership_id: uuid::Uuid::from_u128(3),
                        },
                        sequence: 1,
                    },
                    result: Ok(ZoneQueueEditCommit {
                        inserted_entries: Vec::new(),
                        version: Some(ZoneQueueReadVersion {
                            baseline_revision: 2,
                            working_order: None,
                        }),
                        changed: true,
                    }),
                },
                issues: Vec::new(),
                superseded_zones: Vec::new(),
            }))
            .expect("reply move success");
        let _ = invocation.await.expect("drag task does not panic");
    }

    #[test]
    fn ordered_music_ids_follow_data_source_order() {
        let data_source = MusicListDataSource::from_metas(vec![
            MusicMeta {
                id: test_music_id("m2"),
                ..Default::default()
            },
            MusicMeta {
                id: test_music_id("m1"),
                ..Default::default()
            },
        ]);

        assert_eq!(
            ordered_music_ids_from_data_source(Some(&data_source)),
            vec![test_music_id("m2"), test_music_id("m1")]
        );
    }
}
