//! 本地曲目和音乐库使用同一游标查询。只有首批和刷新需要读取页面结构。
//! 专辑、艺术家保留自己的成员版本与游标，仅复用已挂载列表的追加。
use crate::{
    invoke_sender::InvokeSender,
    ui::{
        catalog_refresh::{self, AppendCatalog, CatalogBrowse},
        widget::{pooled_card_grid::PooledCardGrid, pooled_music_list::MusicListDataSource},
    },
};
use anyhow::{Result, ensure};
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{
    invoke::{GetLibraryMusicsInvoke, InvokeSenderTrait},
    music::MusicMeta,
    music_list::{SortField, SortOrder},
    query::GetLibraryMusicsQuery,
};

const BATCH: usize = 200;

/// 保留失败前请求的排序与滚动意图，重试不改变当前可操作的列表。
#[derive(Component, Clone, Copy)]
pub(super) struct RefreshRequest {
    pub field: SortField,
    pub order: SortOrder,
    pub reset_scroll: bool,
}

impl RefreshRequest {
    pub fn load_count(self, world: &World, entity: Entity, initial: bool) -> usize {
        if !initial && !self.reset_scroll {
            world
                .get::<MusicListDataSource>(entity)
                .map_or(BATCH, |source| source.len().max(BATCH))
        } else {
            BATCH
        }
    }

    pub fn tracks(self, personal: bool, library_id: String, filter: String) -> GetLibraryMusicsInvoke {
        GetLibraryMusicsInvoke {
            query: GetLibraryMusicsQuery {
                personal,
                library_id,
                cursor: None,
                limit: BATCH as u32,
                sort_by: self.field,
                sort_order: self.order,
                has_file: false,
                include_total: true,
            },
            filter,
        }
    }
}

/// 下一页始终延续已显示的查询。成功后才前移游标，失败时仍可重试同一页。
#[derive(Component, Default)]
pub(super) struct NextPage(Option<GetLibraryMusicsInvoke>);

pub(super) struct Tracks {
    pub items: Vec<MusicMeta>,
    pub total: usize,
    pub next: NextPage,
}

impl NextPage {
    pub fn has_more(&self) -> bool {
        self.0.is_some()
    }
}

/// 每次只向后端请求一页。首批取得同范围总数，后续只需游标和新增条目。
async fn read_page(ivk: &InvokeSender, mut request: GetLibraryMusicsInvoke) -> Result<Tracks> {
    let page = ivk.get_library_musics(request.clone()).await?;
    ensure!(
        !page.has_more
            || (!page.items.is_empty() && page.next_cursor.is_some() && page.next_cursor != request.query.cursor),
        "catalog batch made no progress"
    );
    let next = page.has_more.then(|| {
        request.query.cursor = page.next_cursor;
        request.query.limit = BATCH as u32;
        request.query.include_total = false;
        request
    });
    Ok(Tracks {
        items: page.items,
        total: page.total as usize,
        next: NextPage(next),
    })
}

/// 资料刷新恢复已加载的范围。查询被替换时，停止读取后续批次。
pub(super) async fn read(
    ivk: &InvokeSender,
    request: GetLibraryMusicsInvoke,
    count: usize,
    current: impl Fn() -> bool,
) -> Result<Tracks> {
    let mut tracks = read_page(ivk, request).await?;
    while tracks.items.len() < count
        && current()
        && let Some(mut next) = tracks.next.0.take()
    {
        next.query.limit = (count - tracks.items.len()).min(BATCH) as u32;
        let page = read_page(ivk, next).await?;
        tracks.items.extend(page.items);
        tracks.next = page.next;
    }
    Ok(tracks)
}

pub(super) fn append_catalog(ev: On<AppendCatalog>, mut commands: Commands) {
    let page = ev.entity;
    commands.queue(move |world: &mut World| {
        if world.get::<RefreshRequest>(page).is_none() {
            request_next(world, page);
        }
    });
}

pub(super) fn request_next(world: &mut World, page: Entity) {
    let Some(request) = world.get::<NextPage>(page).and_then(|next| next.0.clone()) else {
        return;
    };
    let Some(total) = world.get::<MusicListDataSource>(page).map(|source| source.total_count) else {
        return;
    };
    let Some(token) = catalog_refresh::begin(world, page) else {
        return;
    };
    world
        .commands()
        .trigger(catalog_refresh::spawn(token, async move |ivk| {
            let tracks = read_page(&ivk, request).await?;
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                if !token.is_current(world) {
                    return;
                }
                let parts = catalog_refresh::layout_nodes(world, page);
                append(world, page, &parts, tracks.items, total, tracks.next.has_more());
                world.entity_mut(page).insert(tracks.next);
            });
            Ok(cq)
        }));
}

pub(super) fn append(
    world: &mut World,
    page: Entity,
    parts: &[Entity],
    tracks: Vec<MusicMeta>,
    total: usize,
    has_more: bool,
) {
    let Some(&list) = parts.iter().find(|&&child| {
        world.get::<ui_widget::PooledList>(child).is_some() && world.get::<PooledCardGrid>(child).is_none()
    }) else {
        return;
    };
    let Some(mut source) = world.get_mut::<MusicListDataSource>(page) else {
        return;
    };
    source.append_metas(tracks, total, has_more);
    let loaded = source.len();
    // 已有行的索引和目标均未改变。只让行池扩展可滚动范围，保留焦点与手势。
    let mut pool = world
        .get_mut::<ui_widget::PooledList>(list)
        .expect("matched the mounted track list");
    if pool.total_count != loaded {
        pool.total_count = loaded;
    }
    world.entity_mut(page).insert(CatalogBrowse { loaded, has_more });
}
