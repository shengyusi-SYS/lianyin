//! Exact song-cover demand for directly browsed remote libraries/search results.
//! State belongs to the logical source, so recycling a row retains discoveries.
use super::*;
use lianyin_share::structs::invoke::{GetRemoteSongCoverInvoke, RemoteSongCoverResult};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SongCoverKey {
    endpoint_id: String,
    music_id: MusicId,
    expected_hash: String,
}

#[derive(Default, Component)]
pub(super) struct RemoteSongCovers(HashMap<SongCoverKey, SongCoverStatus>);

enum SongCoverStatus {
    // Preserve a previously displayed cover while a manual request is running.
    Pending(Option<String>),
    Available(String),
    // A negative result is valid for the accepted list data it was checked against.
    NoImage(u32),
}

impl MusicListDataSource {
    pub(super) fn song_cover_endpoint(&self) -> Option<&str> {
        // Queue requests retain their authority/entry-specific route.
        if self.zone_queue.is_some() {
            return None;
        }
        self.cover_endpoint_id
            .as_deref()
            .or_else(|| self.remote_context.as_ref().map(|context| context.endpoint_id.as_str()))
    }
}

impl RemoteSongCovers {
    pub(super) fn resolved_hash(&self, owner: Entity, source: &MusicListDataSource, music: &MusicMeta) -> Option<&str> {
        if self.0.is_empty() {
            return None;
        }
        self.hash(&RequestRemoteSongCover::new(owner, source, music, false)?)
    }

    pub(super) fn hash(&self, request: &RequestRemoteSongCover) -> Option<&str> {
        match self.0.get(&request.key)? {
            SongCoverStatus::Available(hash) | SongCoverStatus::Pending(Some(hash)) => Some(hash),
            _ => None,
        }
    }
}

#[derive(Event, Clone)]
pub(crate) struct RequestRemoteSongCover {
    pub(super) owner: Entity,
    pub(super) source_index: Option<usize>,
    key: SongCoverKey,
    manual: bool,
}

#[derive(Event)]
pub(crate) struct SongCoverSettled(pub(crate) RequestRemoteSongCover);

impl RequestRemoteSongCover {
    pub(crate) fn same_source(&self, other: &Self) -> bool {
        self.owner == other.owner && self.key == other.key
    }

    pub(crate) fn detail_status<'a>(&self, world: &'a World) -> Option<(bool, Option<&'a str>)> {
        if !self.matches(world.get::<MusicListDataSource>(self.owner)?) {
            return None;
        }
        let state = world.get::<RemoteSongCovers>(self.owner)?;
        Some((
            matches!(state.0.get(&self.key), Some(SongCoverStatus::Pending(_))),
            state.hash(self),
        ))
    }

    pub(super) fn new(owner: Entity, source: &MusicListDataSource, music: &MusicMeta, manual: bool) -> Option<Self> {
        let endpoint_id = source.song_cover_endpoint()?;
        Some(Self {
            owner,
            source_index: None,
            key: SongCoverKey {
                endpoint_id: endpoint_id.to_owned(),
                music_id: music.id.clone(),
                expected_hash: music.cover_hash.clone(),
            },
            manual,
        })
    }

    fn matches(&self, source: &MusicListDataSource) -> bool {
        if source.song_cover_endpoint() != Some(self.key.endpoint_id.as_str()) {
            return false;
        }
        let matches_item = |item: &MusicListItem| {
            item.music.id == self.key.music_id && item.music.cover_hash == self.key.expected_hash
        };
        // Normal demand/result delivery checks the already-bound canonical
        // index. Only a source reordered while in flight needs a linear search.
        self.source_index
            .and_then(|index| source.items.get(index))
            .is_some_and(matches_item)
            || source.items.iter().any(matches_item)
    }
}

#[derive(Event)]
pub(super) struct RemoteSongCoverReady {
    request: RequestRemoteSongCover,
    source_revision: u32,
    result: RemoteSongCoverResult,
}

pub(super) fn request_remote_song_cover(
    event: On<RequestRemoteSongCover>,
    sources: Query<Ref<MusicListDataSource>>,
    mut states: Query<&mut RemoteSongCovers>,
    mut commands: Commands,
) {
    let request = &*event;
    let Ok(source) = sources.get(request.owner) else {
        return;
    };
    if !request.matches(&source) {
        return;
    }
    let Ok(mut state) = states.get_mut(request.owner) else {
        return;
    };
    let source_revision = source.last_changed().get();
    let skip = match state.0.get(&request.key) {
        Some(SongCoverStatus::Pending(_)) => true,
        Some(SongCoverStatus::Available(_)) => !request.manual,
        Some(SongCoverStatus::NoImage(revision)) => !request.manual && *revision == source_revision,
        None => false,
    };
    if skip {
        return;
    }
    let previous = state.hash(request).map(str::to_owned);
    state.0.insert(request.key.clone(), SongCoverStatus::Pending(previous));
    let request = request.clone();
    commands.trigger(AsyncTask::spawn(async move |sender| {
        let result = sender
            .get_remote_song_cover(GetRemoteSongCoverInvoke {
                endpoint_id: request.key.endpoint_id.clone(),
                music_id: request.key.music_id.clone(),
                cover_hash: request.key.expected_hash.clone(),
                manual: request.manual,
            })
            .await
            .unwrap_or_else(|error| {
                debug!(%error, "Remote song cover demand did not complete");
                RemoteSongCoverResult::Unavailable
            });
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            world.trigger(RemoteSongCoverReady {
                request: request.clone(),
                source_revision,
                result,
            });
            world.trigger(SongCoverSettled(request));
        });
        Ok(queue)
    }));
}

pub(super) fn install_remote_song_cover(
    event: On<RemoteSongCoverReady>,
    sources: Query<Ref<MusicListDataSource>>,
    parents: Query<&ChildOf>,
    mut states: Query<&mut RemoteSongCovers>,
    mut covers: Query<(Entity, &mut PooledMusicCover, &mut ImageNode)>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let request = &event.request;
    let Ok(mut state) = states.get_mut(request.owner) else {
        return;
    };
    let Some(SongCoverStatus::Pending(previous)) = state.0.get(&request.key) else {
        return;
    };
    let previous = previous.clone();
    let Some(source) = sources.get(request.owner).ok().filter(|source| request.matches(source)) else {
        state.0.remove(&request.key);
        return;
    };
    let retry =
        matches!(event.result, RemoteSongCoverResult::NoImage) && event.source_revision != source.last_changed().get();
    let hash = match &event.result {
        RemoteSongCoverResult::Available(hash) if !hash.is_empty() => {
            state
                .0
                .insert(request.key.clone(), SongCoverStatus::Available(hash.clone()));
            Some(hash)
        }
        RemoteSongCoverResult::NoImage if !retry => {
            state
                .0
                .insert(request.key.clone(), SongCoverStatus::NoImage(event.source_revision));
            None
        }
        _ => {
            // A transient failure settles this binding. A later row/view demand
            // or explicit menu action may try again; there is no timer retry.
            if let Some(hash) = previous.as_ref() {
                state
                    .0
                    .insert(request.key.clone(), SongCoverStatus::Available(hash.clone()));
            } else {
                state.0.remove(&request.key);
            }
            None
        }
    };
    if hash.is_none() && (!retry || previous.is_some()) {
        return;
    }
    for (entity, mut cover, mut node) in &mut covers {
        if cover.music_id != request.key.music_id
            || (cover.cover_hash != request.key.expected_hash && previous.as_ref() != Some(&cover.cover_hash))
        {
            continue;
        }
        let owner = std::iter::once(entity)
            .chain(parents.iter_ancestors::<ChildOf>(entity))
            .find(|owner| sources.contains(*owner));
        if owner != Some(request.owner) {
            continue;
        }
        if let Some(hash) = hash
            && cover.cover_hash != *hash
        {
            cover.retire_image(&mut node);
            cover.cover_hash.clone_from(hash);
            node.color = Color::WHITE;
        }
        cover.load = CoverLoad::Local;
        redraw.write(RequestRedraw);
    }
}
