//! 专辑和艺术家详情共用的双窗口读取。页面只投影各自的标题、封面和关联卡片。
use crate::{
    router_setup::*,
    ui::{
        catalog_refresh::{self, CatalogQueryState, CatalogQueryToken, RefreshCatalogView},
        catalog_source::{CatalogSource, DetailKind},
        widget::pooled_music_list::{MusicListDataSource, replace_music_list_source},
    },
};
use anyhow::{Result, ensure};
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{
    invoke::{GetAlbumTracksInvoke, GetArtistTracksInvoke, InvokeSenderTrait},
    music::MusicMeta,
    query::RemoteTrackCursor,
};

const LIMIT: usize = 200;

#[derive(Clone, Copy)]
enum Window {
    Refresh,
    Tracks(u32),
    Related(u32),
}

#[derive(Component, Clone)]
struct DetailQuery {
    source: CatalogSource,
    cover_hash_hint: String,
    window: Window,
    member_revision: Option<String>,
    continuation: Option<RemoteTrackCursor>,
}

pub(super) fn mount(world: &mut World, parent: Entity, params: &PageArgs, source: CatalogSource) -> Entity {
    let (name, recovery) = match source.kind {
        DetailKind::Album { .. } => ("album_detail_page", R_ALBUMS),
        DetailKind::Artist => ("artist_detail_page", R_ARTISTS),
    };
    let cover_hash_hint = source
        .catalog
        .as_ref()
        .and_then(|_| params.raw("cover_hash_hint"))
        .unwrap_or_default()
        .to_owned();
    let entity = world
        .spawn((
            ChildOf(parent),
            Name::new(name),
            super::music::catalog_workspace(),
            if source.catalog.as_ref().is_some_and(|id| id.scope.endpoint_id.is_some()) {
                CatalogQueryState::explicit_only()
            } else {
                CatalogQueryState::default()
            },
            if source
                .catalog
                .as_ref()
                .is_some_and(|id| id.scope.personal && id.scope.endpoint_id.is_none())
            {
                crate::ui::catalog_source::MusicView::Personal
            } else {
                crate::ui::catalog_source::MusicView::Collected
            },
            catalog_refresh::CatalogDetailRecovery(recovery),
            DetailQuery {
                source,
                cover_hash_hint,
                window: Window::Refresh,
                member_revision: None,
                continuation: None,
            },
        ))
        .observe(refresh)
        .observe(append_catalog)
        .observe(append_related_catalog)
        .observe(retry_catalog)
        .id();
    request(world, entity);
    entity
}

fn refresh(ev: On<RefreshCatalogView>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| read_window(world, entity, Window::Refresh));
}

fn retry_catalog(ev: On<catalog_refresh::RetryCatalogWindow>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| request(world, entity));
}

fn append_catalog(ev: On<catalog_refresh::AppendCatalog>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        if let Some(browse) = world
            .get::<catalog_refresh::CatalogBrowse>(entity)
            .filter(|b| b.has_more)
        {
            read_window(world, entity, Window::Tracks(browse.loaded as u32));
        }
    });
}

fn append_related_catalog(ev: On<catalog_refresh::AppendRelatedCatalog>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        if let Some(browse) = world
            .get::<catalog_refresh::RelatedCatalogBrowse>(entity)
            .filter(|b| b.has_more)
        {
            read_window(world, entity, Window::Related(browse.loaded as u32));
        }
    });
}

fn read_window(world: &mut World, entity: Entity, window: Window) {
    if let Some(mut query) = world.get_mut::<DetailQuery>(entity) {
        query.window = window;
        request(world, entity);
    }
}

struct Read {
    token: CatalogQueryToken,
    initial: bool,
    query: DetailQuery,
    load_count: usize,
    related_count: usize,
    related_revision: Option<String>,
}

pub(super) fn hero_cover(
    hash: String,
    endpoint: Option<String>,
    radius: BorderRadius,
    icon: bevy_resvg::prelude::UiSvg,
) -> impl Bundle {
    use crate::ui::widget::catalog_cover::{CatalogCover, CatalogCoverFallback};
    use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};
    (
        CatalogCover::new(hash, endpoint),
        Node {
            border_radius: radius,
            ..default()
        },
        bevy_flair::prelude::ClassList::new("ordinary-catalog-hero-cover"),
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        children![(
            CatalogCoverFallback,
            icon,
            Node {
                width: Val::Px(36.0),
                height: Val::Px(36.0),
                ..default()
            },
            ThemeTextColor(tokens::TEXT_MUTED),
        )],
    )
}

pub(super) fn track_statistics(endpoint: Option<&str>, text: String) -> impl Bundle + use<> {
    use crate::ui::source_label::SourceLabel;
    (
        Node {
            flex_wrap: FlexWrap::Wrap,
            max_width: Val::Percent(100.0),
            ..default()
        },
        Children::spawn(bevy::ecs::spawn::SpawnWith({
            let source = endpoint.map(|id| SourceLabel::new(id, "").suffix(" · ".into()));
            move |parent: &mut ChildSpawner| {
                if let Some(label) = source {
                    parent.spawn((Text::new(label.initial_text()), label, stat_style()));
                }
                parent.spawn((TrackStatistics, Text::new(text), stat_style()));
            }
        })),
    )
}

pub(super) fn stat_style() -> impl Bundle {
    (
        ui_widget::ui_text_font(13.0),
        bevy::text::LineHeight::RelativeToFont(1.5),
        ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_MUTED),
    )
}

#[derive(Component)]
pub(super) struct TrackStatistics;

pub(super) fn statistics(i18n: &crate::i18n::I18n, total: usize, duration: u64, partial: bool) -> String {
    if partial {
        super::music::category_count(i18n, total, "catalog-loaded-summary")
    } else {
        super::music::catalog_track_summary(i18n, total, duration)
    }
}

pub(super) struct Page<H, R> {
    pub header: H,
    pub related: Vec<R>,
    pub tracks: Vec<MusicMeta>,
    pub total: u64,
    pub has_more: bool,
    continuation: Option<RemoteTrackCursor>,
    pub related_total: u64,
    revision: String,
    related_revision: String,
    related_has_more: bool,
}

fn request(world: &mut World, entity: Entity) {
    let Some(query) = world.get::<DetailQuery>(entity).cloned() else {
        return;
    };
    let initial = !catalog_refresh::has_results(world, entity);
    let Some(token) = catalog_refresh::begin(world, entity) else {
        return;
    };
    let related = world.get::<catalog_refresh::RelatedCatalogBrowse>(entity);
    let read = Read {
        token,
        initial,
        query,
        load_count: world
            .get::<MusicListDataSource>(entity)
            .map_or(LIMIT, |s| s.len().max(LIMIT)),
        related_count: related.map_or(LIMIT, |b| b.loaded.max(LIMIT)),
        related_revision: related.map(|b| b.revision.clone()),
    };
    if initial {
        catalog_refresh::show_initial_loading(world, entity);
    }
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    world
        .commands()
        .trigger(catalog_refresh::spawn(token, move |ivk| async move {
            let source = &read.query.source;
            let reference = source.catalog.as_ref();
            let ivk = &ivk;
            let mut cq = CommandQueue::default();
            match &source.kind {
                DetailKind::Album { album_artist } => {
                    let page = read
                        .load(
                            &mut cq,
                            |offset, limit, related_offset, related_limit, continuation| async move {
                                let p = ivk
                                    .get_album_tracks(GetAlbumTracksInvoke {
                                        object_id: reference.map(|c| c.object_id.clone()).unwrap_or_default(),
                                        scope: reference.map(|c| c.scope.clone()).unwrap_or_default(),
                                        continuation,
                                        offset,
                                        limit,
                                        related_offset,
                                        related_limit,
                                        album: source.name.clone(),
                                        album_artist: album_artist.clone().unwrap_or_default(),
                                    })
                                    .await?;
                                Ok(Page {
                                    header: p.album,
                                    related: p.artists,
                                    continuation: p.continuation,
                                    tracks: p.tracks,
                                    total: p.total,
                                    has_more: p.has_more,
                                    related_total: p.related_total,
                                    revision: p.revision,
                                    related_revision: p.related_revision,
                                    related_has_more: p.related_has_more,
                                })
                            },
                        )
                        .await?;
                    if let Some(page) = page {
                        super::album_detail::render(&mut cq, read.presentation(i18n), page);
                    }
                }
                DetailKind::Artist => {
                    let page = read
                        .load(
                            &mut cq,
                            |offset, limit, related_offset, related_limit, continuation| async move {
                                let p = ivk
                                    .get_artist_tracks(GetArtistTracksInvoke {
                                        object_id: reference.map(|c| c.object_id.clone()).unwrap_or_default(),
                                        scope: reference.map(|c| c.scope.clone()).unwrap_or_default(),
                                        continuation,
                                        offset,
                                        limit,
                                        related_offset,
                                        related_limit,
                                        artist: source.name.clone(),
                                    })
                                    .await?;
                                Ok(Page {
                                    header: (p.avatar_cover_hash, p.total_duration_ms),
                                    related: p.albums,
                                    continuation: p.continuation,
                                    tracks: p.tracks,
                                    total: p.total,
                                    has_more: p.has_more,
                                    related_total: p.related_total,
                                    revision: p.revision,
                                    related_revision: p.related_revision,
                                    related_has_more: p.related_has_more,
                                })
                            },
                        )
                        .await?;
                    if let Some(page) = page {
                        super::artist_detail::render(&mut cq, read.presentation(i18n), page);
                    }
                }
            }
            Ok(cq)
        }));
}

pub(super) struct Presentation {
    pub token: CatalogQueryToken,
    pub initial: bool,
    pub related_only: bool,
    pub source: CatalogSource,
    pub cover_hash_hint: String,
    pub i18n: crate::i18n::I18n,
}

impl Read {
    fn presentation(self, i18n: crate::i18n::I18n) -> Presentation {
        Presentation {
            token: self.token,
            initial: self.initial,
            related_only: matches!(self.query.window, Window::Related(_)),
            source: self.query.source,
            cover_hash_hint: self.query.cover_hash_hint,
            i18n,
        }
    }

    async fn load<H, R, F: Future<Output = Result<Page<H, R>>> + Send>(
        &self,
        cq: &mut CommandQueue,
        fetch: impl Fn(u32, u32, u32, u32, Option<RemoteTrackCursor>) -> F,
    ) -> Result<Option<Page<H, R>>> {
        let token = self.token;
        let entity = token.entity();
        let window = self.query.window;
        let limit = LIMIT as u32;
        let mut page = match window {
            Window::Refresh => fetch(0, limit, 0, limit, None).await?,
            Window::Tracks(offset) => fetch(offset, limit, 0, 1, self.query.continuation.clone()).await?,
            Window::Related(offset) => fetch(0, 1, offset, limit, None).await?,
        };
        if !matches!(window, Window::Refresh)
            && self
                .query
                .member_revision
                .as_ref()
                .is_some_and(|rev| rev != &page.revision)
            || matches!(window, Window::Related(_))
                && self
                    .related_revision
                    .as_ref()
                    .is_some_and(|rev| rev != &page.related_revision)
        {
            cq.push(move |world: &mut World| {
                if token.is_current(world) {
                    read_window(world, entity, Window::Refresh);
                }
            });
            return Ok(None);
        }
        ensure!(
            !page.has_more || !page.tracks.is_empty(),
            "catalog batch made no progress"
        );
        ensure!(
            !page.related_has_more || !page.related.is_empty(),
            "related catalog batch made no progress"
        );
        if matches!(window, Window::Refresh) {
            while page.has_more && page.tracks.len() < self.load_count {
                let loaded = page.tracks.len();
                let next = fetch(
                    loaded as u32,
                    (self.load_count - loaded).min(LIMIT) as u32,
                    0,
                    1,
                    page.continuation.take(),
                )
                .await?;
                page.check_revision(&next)?;
                ensure!(
                    !next.has_more || !next.tracks.is_empty(),
                    "catalog batch made no progress"
                );
                page.has_more = next.has_more;
                page.total = next.total;
                page.continuation = next.continuation;
                page.tracks.extend(next.tracks);
            }
            while page.related_has_more && page.related.len() < self.related_count {
                let loaded = page.related.len();
                let next = fetch(
                    0,
                    1,
                    loaded as u32,
                    (self.related_count - loaded).min(LIMIT) as u32,
                    None,
                )
                .await?;
                page.check_revision(&next)?;
                ensure!(
                    !next.related_has_more || !next.related.is_empty(),
                    "related catalog batch made no progress"
                );
                page.related_has_more = next.related_has_more;
                page.related_total = next.related_total;
                page.related.extend(next.related);
            }
        }
        let revision = std::mem::take(&mut page.revision);
        let continuation = page.continuation.take();
        let duration = continuation.as_ref().map(|c| c.duration_ms);
        let related = catalog_refresh::RelatedCatalogBrowse {
            loaded: page.related.len()
                + match window {
                    Window::Related(offset) => offset as usize,
                    _ => 0,
                },
            has_more: page.related_has_more,
            revision: std::mem::take(&mut page.related_revision),
        };
        let append = matches!(window, Window::Tracks(_))
            .then(|| (std::mem::take(&mut page.tracks), page.total as usize, page.has_more));
        cq.push(move |world: &mut World| {
            if !token.is_current(world) {
                return;
            }
            if let Some(mut query) = world.get_mut::<DetailQuery>(entity) {
                query.member_revision = Some(revision);
                if !matches!(window, Window::Related(_)) {
                    query.continuation = continuation;
                }
            }
            if let Some((tracks, total, has_more)) = append {
                let children = catalog_refresh::descendants(world, entity);
                if let Some(ms) = duration
                    && let Some(&stats) = children.iter().find(|&&e| world.get::<TrackStatistics>(e).is_some())
                {
                    let text = statistics(world.resource::<crate::i18n::I18n>(), total, ms, has_more);
                    super::music::set_catalog_text(world, stats, text);
                }
                let Some(list) = children
                    .into_iter()
                    .find(|&child| world.get::<ui_widget::PooledList>(child).is_some())
                else {
                    return;
                };
                let mut source = MusicListDataSource::from_metas(tracks);
                let mut previous = std::mem::take(
                    &mut world
                        .get_mut::<MusicListDataSource>(entity)
                        .expect("mounted catalog owns source")
                        .items,
                );
                previous.append(&mut source.items);
                source.items = previous;
                source.layout_loaded_only = true;
                source.total_count = total;
                source.fully_loaded = !has_more;
                world.entity_mut(entity).insert(catalog_refresh::CatalogBrowse {
                    loaded: source.len(),
                    has_more,
                });
                replace_music_list_source(world, list, source);
            } else {
                world.entity_mut(entity).insert(related);
            }
        });
        Ok((!matches!(window, Window::Tracks(_))).then_some(page))
    }
}

impl<H, R> Page<H, R> {
    fn check_revision(&self, next: &Self) -> Result<()> {
        ensure!(
            self.revision == next.revision && self.related_revision == next.related_revision,
            "catalog membership changed during refresh; retry the current detail"
        );
        Ok(())
    }
}

use crate::ui::{playback_projection::selection_feedback, player_state_cache::PlayerStateCache};
use lianyin_share::structs::{invoke::LianYinInvoke, music::MusicId};

pub(super) fn play_first(
    owner: Entity,
    source: CatalogSource,
) -> impl FnMut(On<ui_widget::TapActivate>, Commands, Query<&MusicListDataSource>, Option<Res<PlayerStateCache>>) {
    move |_, mut commands: Commands, lists: Query<&MusicListDataSource>, cache: Option<Res<PlayerStateCache>>| {
        let Ok(list) = lists.get(owner) else { return };
        let Some(first) = list.items.first() else { return };
        play_selection(
            &mut commands,
            cache.as_deref(),
            &first.music,
            list.items.iter().map(|item| item.music.id.clone()).collect(),
            source.clone(),
        );
    }
}

pub(crate) fn play_selection(
    commands: &mut Commands,
    cache: Option<&PlayerStateCache>,
    music: &MusicMeta,
    music_ids: Vec<MusicId>,
    source: CatalogSource,
) {
    let Some(guard) = selection_feedback::selection_guard(commands, cache, None) else {
        return;
    };
    let zone_id = guard.target.zone_id.clone();
    let label = match source.kind {
        DetailKind::Album { .. } => "play_album",
        DetailKind::Artist => "play_artist",
    };
    let music_id = music.id.clone();
    let selection = music.selection.clone();
    let task = selection_feedback::selection_task(commands, guard.clone(), Some(music.clone()), async move |sender| {
        let (source_context, descriptor) = source.playback(music_ids);
        let result = sender
            .play_music(LianYinInvoke {
                selection,
                music_id,
                guard,
                source_context,
                source_descriptor: Some(descriptor),
                remote_context: None,
            })
            .await;
        Ok(selection_feedback::selection_result(result, label, Some(zone_id)))
    });
    commands.trigger(task);
}
