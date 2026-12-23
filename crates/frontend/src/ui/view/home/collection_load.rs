//! Library and musiclist previews own independent snapshots. Changes while hidden
//! or while a read is in flight collapse into a single read on the active page.
use super::*;

#[derive(Component)]
pub(super) struct HomeCollectionLoad {
    pub(super) token: Uuid,
    pub(super) generation: u64,
    pub(super) status: HomeContentLoadStatus,
    pub(super) dirty: bool,
    pub(super) running: bool,
}

impl HomeCollectionLoad {
    pub(super) fn new(token: Uuid, generation: u64) -> Self {
        Self {
            token,
            generation,
            status: HomeContentLoadStatus::Loading,
            dirty: false,
            running: true,
        }
    }
}

pub(super) fn dirty_libraries<E: Event>(
    _: On<E>,
    mut loads: Query<&mut HomeCollectionLoad, With<HomeLibraryContainer>>,
) {
    for mut load in &mut loads {
        load.dirty = true;
    }
}

pub(super) fn invalidate_home_libraries_from_scan(
    event: On<ScanProgress>,
    mut loads: Query<&mut HomeCollectionLoad, With<HomeLibraryContainer>>,
) {
    // In-progress counts are already projected by the library row. Refresh the
    // collection itself at completion, without re-querying it on every progress event.
    if matches!(&event.t,ScanProgressType::Library(libs) if libs.iter().any(|library|!library.is_scanning)) {
        for mut load in &mut loads {
            load.dirty = true;
        }
    }
}

pub(super) fn dispatch_collections(
    navigation: Res<PageNavigationState>,
    parents: Query<&ChildOf>,
    mut loads: Query<(Entity, &mut HomeCollectionLoad, Has<HomeLibraryContainer>)>,
    i18n: Res<crate::i18n::I18n>,
    icons: Res<ResSvgIcons>,
    mut commands: Commands,
) {
    if navigation.has_pending() {
        return;
    }
    let Some(page) = navigation
        .current()
        .filter(|page| page.route_id == R_HOME)
        .and_then(|page| page.instance())
    else {
        return;
    };
    for (owner, mut state, library) in &mut loads {
        if !state.dirty || state.running || !parents.iter_ancestors(owner).any(|ancestor| ancestor == page) {
            continue;
        }
        state.generation = state.generation.wrapping_add(1);
        state.dirty = false;
        state.running = true;
        commands.trigger(if library {
            init_home_library_task(i18n.clone(), state.token, state.generation)
        } else {
            init_home_musiclists_task(icons.icons.clone(), state.token, state.generation)
        });
    }
}

pub(super) fn finish(
    world: &mut World,
    token: Uuid,
    generation: u64,
    ok: bool,
) -> Option<(Entity, HomeContentLoadApplication)> {
    let mut query = world.query::<(Entity, &mut HomeCollectionLoad)>();
    let (owner, mut state) = query
        .iter_mut(world)
        .find(|(_, state)| state.token == token && state.generation == generation)?;
    state.running = false;
    if state.dirty {
        return None;
    }
    let decision = decide_home_content_load_application(state.status, ok);
    state.status = match decision {
        HomeContentLoadApplication::RenderReady => HomeContentLoadStatus::Ready,
        HomeContentLoadApplication::ClearInitialLoading => HomeContentLoadStatus::Error,
        HomeContentLoadApplication::PreserveReady => HomeContentLoadStatus::Stale,
    };
    Some((owner, decision))
}

pub(super) fn init_home_library_task(i18n: crate::i18n::I18n, token: Uuid, generation: u64) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();

        let libs_result = ivk
            .get_library(GetLibraryInvoke {
                ids: None,
                parent_filter: ParentFilter::Root,
            })
            .await;

        cq.push(move |world: &mut World| {
            let Some((e, decision)) = finish(world, token, generation, libs_result.is_ok()) else {
                return;
            };
            match decision {
                HomeContentLoadApplication::ClearInitialLoading => {
                    warn!("home library load failed before first snapshot; preserving action card");
                    sections::update_libraries(world, e, Vec::new(), &i18n);
                }
                HomeContentLoadApplication::PreserveReady => {
                    warn!("home library refresh failed; preserving current cards");
                }
                HomeContentLoadApplication::RenderReady => {
                    let Ok(top_libs) = libs_result else {
                        return;
                    };
                    let has_library = top_libs
                        .iter()
                        .any(|library| !library.private.is_default || library.stats.music_count > 0);
                    world.entity_mut(e).insert(listening::HasContent(has_library));
                    sections::update_libraries(world, e, top_libs, &i18n);
                }
            }
        });

        Ok(cq)
    })
}

pub(super) fn init_home_musiclists_task(icons: SvgIconsArc, token: Uuid, generation: u64) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let musiclists_result: Result<Vec<MusicListDisplayMeta>, _> = ivk.get_musiclists_meta().await;
        let identity = if musiclists_result.as_ref().is_ok_and(|lists| {
            lists
                .iter()
                .any(|meta| crate::ui::display_name::needs_local_name_identity(&meta.music_list))
        }) {
            ivk.get_local_identity().await.ok()
        } else {
            None
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some((container, decision)) = finish(world, token, generation, musiclists_result.is_ok()) else {
                return;
            };
            match decision {
                HomeContentLoadApplication::ClearInitialLoading => {
                    warn!("home musiclists load failed before first snapshot; preserving import action card");
                    clear_home_container_data(world, container);
                }
                HomeContentLoadApplication::PreserveReady => {
                    warn!("home musiclists refresh failed; preserving current cards");
                }
                HomeContentLoadApplication::RenderReady => {
                    let Ok(musiclists) = musiclists_result else {
                        return;
                    };
                    let i18n = world.resource::<crate::i18n::I18n>().clone();
                    let system_id = identity.as_ref().map(|id| format!("{}:Favorites", id.public_key));
                    let has_lists = musiclists
                        .iter()
                        .any(|meta| system_id.as_ref() != Some(&meta.music_list.id) || meta.music_list.music_count > 0);
                    world.entity_mut(container).insert(listening::HasContent(has_lists));
                    sections::update_musiclists(
                        world,
                        container,
                        musiclists,
                        &icons,
                        &i18n,
                        identity.as_ref().map(|identity| identity.public_key.as_str()),
                    );
                }
            }
        });
        Ok(cq)
    })
}
