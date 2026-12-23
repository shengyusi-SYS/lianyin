//! 文件管理跟随明确实例；目录资料和资源观察分别用于显示与操作。
use crate::{plugin::AsyncTask, ui::popup::PopupLayer};
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{
    invoke::{
        CachedAudio, GetMusicFileDetailInvoke, InvokeSenderTrait, MusicFileDetail, MusicFileDetailTarget,
        RefreshMusicMetadataInvoke, SaveToLibraryInvoke,
    },
    music::{Music, MusicId, MusicMeta},
    resource::{ResourceInstanceId, ResourceObservation},
};
use ui_widget::{TapActivate, design_system as ds};

mod artwork;
mod like;
mod positions;
mod presentation;

#[derive(Event, Clone)]
pub(crate) struct OpenMusicDetailDialog {
    pub opener: Entity,
    pub music_id: MusicId,
    pub fallback_meta: MusicMeta,
    pub unmaterialized_remote: bool,
    pub origin: DetailOrigin,
}

/// Only the entry that was activated can pin the initial file. Browsing other
/// copies in the resulting dialog never changes the playing instance.
#[derive(Clone)]
pub(crate) enum DetailOrigin {
    Catalog(Option<Box<DetailRow>>),
    Cached(ResourceInstanceId),
    Playing(Option<lianyin_share::structs::player_state::HostPlaybackFile>),
}

/// Keep the originating entry stable when its virtual row is rebound.
#[derive(Clone)]
pub(crate) struct DetailRow(
    pub Entity,
    pub super::pooled_music_list::MusicListItem,
    pub Option<super::pooled_music_list::RequestRemoteSongCover>,
);

impl DetailRow {
    pub(super) fn matches(&self, bound: &super::pooled_music_list::MusicListItem) -> bool {
        self.1.reference_music_id() == bound.reference_music_id()
            && self.1.music.selection == bound.music.selection
            && self.1.playlist_track == bound.playlist_track
            && self.1.musiclist_track == bound.musiclist_track
            && self.1.remote_music_endpoint == bound.remote_music_endpoint
    }
}

#[derive(Component)]
struct MusicDetailState {
    // The selected file can change owners without changing the entry that opened this view.
    original_id: MusicId,
    member: Option<i64>,
    detail: MusicFileDetail,
    explicit_file: Option<ResourceInstanceId>,
    file_snapshot_known: bool,
    generation: u64,
    busy: bool,
    pending_reload: bool,
    position_preview: Vec<MusicId>,
    unmaterialized_remote: bool,
    view: presentation::MusicDetailView,
}
impl MusicDetailState {
    fn playback_file(&self) -> Option<lianyin_share::structs::invoke::ResourceFileTarget> {
        use lianyin_share::structs::{invoke::ResourceFileTarget, resource::ResourceRetention};
        let file = self.detail.selected_file()?;
        if self.busy
            || !file.availability.allows_refresh()
            || self.explicit_file.is_some_and(|id| id != file.observation.instance_id)
        {
            return None;
        }
        match &file.save_to_library {
            Some(SaveToLibraryInvoke::Cache(item)) => Some(ResourceFileTarget::Cache(item.clone())),
            _ if file.retention == ResourceRetention::Cache => None,
            _ => Some(ResourceFileTarget::Library {
                original_id: self.detail.music.meta.id.clone(),
                observation: file.observation,
            }),
        }
    }
}

#[derive(Component)]
struct RefreshMusicDetail(Entity);
#[derive(Component)]
struct SaveMusicDetail(Entity);
#[derive(Component)]
struct DeleteMusicDetail(Entity);
#[derive(Component)]
struct ConfirmResourceDeletion {
    owner: Entity,
    observation: ResourceObservation,
}
#[derive(Component)]
struct CancelResourceDeletion(Entity);
#[derive(Component)]
struct MusicDetailResourceSelect(Entity);

pub struct MusicDetailDialogPlugin;
impl Plugin for MusicDetailDialogPlugin {
    fn build(&self, app: &mut App) {
        artwork::install(app);
        like::install(app);
        positions::install(app);
        app.add_systems(Update, crate::ui::observer::cache_actions::sync_play_buttons)
            .add_observer(open_music_detail)
            .add_observer(refresh_music_detail)
            .add_observer(save_music_detail)
            .add_observer(delete_music_detail)
            .add_observer(confirm_resource_deletion)
            .add_observer(cancel_resource_deletion)
            .add_observer(on_detail_metadata_updated);
    }
}

fn open_music_detail(ev: On<OpenMusicDetailDialog>, mut commands: Commands) {
    let target = ev.event().clone();
    commands.queue(move |world: &mut World| spawn_music_detail(world, target));
}

pub(crate) fn open_cached_detail(world: &mut World, opener: Entity, item: CachedAudio) {
    let target = OpenMusicDetailDialog {
        opener,
        music_id: item.meta.id.clone(),
        fallback_meta: item.meta,
        unmaterialized_remote: false,
        origin: DetailOrigin::Cached(item.file.observation.instance_id),
    };
    world.trigger(target);
}

#[derive(Component)]
struct PlayedFrom {
    label: &'static str,
    quality: String,
}

fn playing_source(
    music_id: &mut MusicId,
    quality: &str,
    file: lianyin_share::structs::player_state::HostPlaybackFile,
) -> (Option<ResourceInstanceId>, PlayedFrom) {
    use lianyin_share::structs::player_state::{HostFileLocation as Location, HostPlaybackFile as File};
    let (selected, label) = match file {
        File::Local { instance, location } => (
            Some(instance),
            match location {
                Location::Cache => "music-detail-retention-cache",
                Location::NetworkMount => "music-detail-source-mount",
                Location::Folder => "music-detail-source-folder",
            },
        ),
        File::External(id) => {
            *music_id = id;
            (None, "music-detail-source-service")
        }
        File::Peer(id) => {
            *music_id = id;
            (None, "music-detail-source-peer")
        }
    };
    (
        selected,
        PlayedFrom {
            label,
            quality: quality.to_owned(),
        },
    )
}

fn spawn_music_detail(world: &mut World, mut target: OpenMusicDetailDialog) {
    let already_open = world
        .query_filtered::<(&MusicDetailState, &Visibility), With<ds::ModalParts>>()
        .iter(world)
        .any(|(_, visibility)| *visibility != Visibility::Hidden);
    if already_open {
        return;
    }
    let Ok(layer) = world.query_filtered::<Entity, With<PopupLayer>>().single(world) else {
        return;
    };
    let (row, selected, playing) = match target.origin {
        DetailOrigin::Catalog(row) => (row.map(|row| *row), None, None),
        DetailOrigin::Cached(instance) => (None, Some(instance), None),
        DetailOrigin::Playing(None) => (None, None, None),
        DetailOrigin::Playing(Some(file)) => {
            let (instance, origin) = playing_source(&mut target.music_id, &target.fallback_meta.quality, file);
            (None, instance, Some(origin))
        }
    };
    let Some((root, view)) = presentation::mount(
        world,
        layer,
        target.opener,
        row,
        !target.unmaterialized_remote,
        selected.is_some() && playing.is_none(),
    ) else {
        return;
    };
    if let Some(playing) = playing {
        world.entity_mut(root).insert(playing);
    }
    load_detail(
        world,
        root,
        view,
        target.music_id,
        target.fallback_meta.selection.as_ref().map(|s| s.member_id),
        target.fallback_meta,
        target.unmaterialized_remote,
        selected,
    );
}

pub(crate) fn mount_music_detail_page(
    world: &mut World,
    root: Entity,
    back: Entity,
    music_id: MusicId,
    member: Option<i64>,
) {
    let view = presentation::mount_page(world, root, back);
    load_detail(world, root, view, music_id, member, MusicMeta::default(), false, None);
}

fn load_detail(
    world: &mut World,
    root: Entity,
    view: presentation::MusicDetailView,
    music_id: MusicId,
    member: Option<i64>,
    fallback_meta: MusicMeta,
    unmaterialized_remote: bool,
    selected: Option<ResourceInstanceId>,
) {
    let music = Music {
        meta: fallback_meta,
        ..default()
    };
    let detail = MusicFileDetail {
        catalog_music_id: music.meta.id.clone(),
        music,
        ..default()
    };
    let busy = !unmaterialized_remote;
    world.entity_mut(root).insert(MusicDetailState {
        original_id: music_id.clone(),
        member,
        detail,
        explicit_file: selected,
        file_snapshot_known: unmaterialized_remote,
        generation: 0,
        pending_reload: false,
        position_preview: Vec::new(),
        unmaterialized_remote,
        busy,
        view,
    });
    presentation::render(world, root);
    if busy {
        let target = selected
            .map(MusicFileDetailTarget::Resource)
            .unwrap_or_else(|| MusicFileDetailTarget::Music(music_id.clone()));
        world.trigger(detail_request(root, 0, target, music_id, None));
    }
}

fn live_detail(world: &World, entity: Entity) -> Option<&MusicDetailState> {
    world
        .get::<MusicDetailState>(entity)
        .filter(|_| world.get::<Visibility>(entity) != Some(&Visibility::Hidden))
}

fn catalog_facts(music: &Music) -> Vec<(&'static str, String)> {
    let m = &music.meta;
    let d = &music.detail;
    let number = |value: u64| {
        if value == 0 { String::new() } else { value.to_string() }
    };
    vec![
        ("music-detail-duration", catalog_duration(m.duration_ms)),
        ("music-detail-album-artist", m.album_artist.clone()),
        ("music-detail-track", number(m.track_number.into())),
        ("music-detail-disc", number(m.disc_number.into())),
        ("music-detail-year", number(m.year.into())),
        ("music-detail-genre", m.genre.clone()),
        ("music-detail-composer", d.composer.clone()),
        ("music-detail-lyricist", d.lyricist.clone()),
        ("music-detail-language", d.language.clone()),
        ("music-detail-comment", d.comment.clone()),
        ("music-detail-alias", d.alias.join(" / ")),
        ("music-detail-bpm", d.bpm.map(|v| v.to_string()).unwrap_or_default()),
        ("music-detail-isrc", d.isrc.clone()),
        ("music-detail-publisher", d.publisher.clone()),
        ("music-detail-copyright", d.copyright.clone()),
    ]
}

fn catalog_duration(ms: u32) -> String {
    if ms > 0 {
        crate::ui::widget::control_bar::format_time_ms(u64::from(ms))
    } else {
        String::new()
    }
}

fn audio_facts(music: &Music) -> Vec<(&'static str, String)> {
    let detail = &music.detail;
    vec![
        ("music-detail-format", detail.format.clone()),
        (
            "music-detail-bit-depth",
            (detail.bits_per_sample > 0)
                .then(|| format!("{} bit", detail.bits_per_sample))
                .unwrap_or_default(),
        ),
        (
            "music-detail-size",
            (music.meta.size > 0)
                .then(|| format_file_size(music.meta.size))
                .unwrap_or_default(),
        ),
        ("music-detail-duration", catalog_duration(music.meta.duration_ms)),
        (
            "music-detail-sample-rate",
            (detail.sample_rate > 0)
                .then(|| format!("{} Hz", detail.sample_rate))
                .unwrap_or_default(),
        ),
        (
            "music-detail-bitrate",
            (detail.bitrate > 0)
                .then(|| format!("{} kbps", detail.bitrate))
                .unwrap_or_default(),
        ),
    ]
}

pub(crate) fn format_file_size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let unit = units
        .iter()
        .enumerate()
        .rev()
        .find(|(index, _)| bytes >= 1000u64.pow(*index as u32));
    match unit {
        Some((index, unit)) if index > 0 => format!("{:.1} {unit}", bytes as f64 / 1000_f64.powi(index as i32)),
        _ => format!("{bytes} B"),
    }
}

fn detail_target(state: &MusicDetailState) -> MusicFileDetailTarget {
    state
        .explicit_file
        .or(state.detail.selected_resource)
        .map(MusicFileDetailTarget::Resource)
        .unwrap_or_else(|| MusicFileDetailTarget::Music(state.original_id.clone()))
}

fn can_refresh_detail(state: &MusicDetailState) -> bool {
    !state.busy
        && state.detail.music.private.scrape_status != lianyin_share::structs::music::ScrapeStatus::InProgress
        && state
            .detail
            .selected_file()
            .is_some_and(|file| file.availability.allows_refresh())
}

fn save_music_detail(ev: On<TapActivate>, buttons: Query<&SaveMusicDetail>, mut commands: Commands) {
    let source = ev.entity;
    let Ok(&SaveMusicDetail(owner)) = buttons.get(source) else {
        return;
    };
    commands.queue(move |world: &mut World| {
        let Some(state) = live_detail(world, owner).filter(|state| !state.busy) else {
            return;
        };
        let Some(request) = state
            .detail
            .selected_file()
            .and_then(|file| file.save_to_library.clone())
        else {
            return;
        };
        save_detail(world, owner, request);
    });
}

fn save_detail(world: &mut World, owner: Entity, request: SaveToLibraryInvoke) {
    let retires_cache = matches!(request, SaveToLibraryInvoke::Cache(_));
    let Some(mut state) = world.get_mut::<MusicDetailState>(owner) else {
        return;
    };
    state.generation += 1;
    let generation = state.generation;
    state.busy = true;
    presentation::sync_controls(world, owner);
    world.trigger(crate::ui::observer::cache_actions::save(
        request,
        move |world, outcome| {
            if live_detail(world, owner).is_none_or(|state| state.generation != generation) {
                return false;
            }
            let Some(mut state) = world.get_mut::<MusicDetailState>(owner) else {
                return false;
            };
            state.busy = false;
            let pending = std::mem::take(&mut state.pending_reload);
            let retired = retires_cache && outcome == Some(lianyin_share::structs::invoke::CatalogEditOutcome::Applied);
            if outcome.is_some() || pending {
                let target = if retired {
                    // The old observation must not be actionable if the follow-up read fails.
                    state.explicit_file = None;
                    let previous = state.detail.selected_resource.take();
                    state
                        .detail
                        .resources
                        .retain(|file| Some(file.observation.instance_id) != previous);
                    state.file_snapshot_known = false;
                    MusicFileDetailTarget::Music(state.original_id.clone())
                } else {
                    detail_target(&state)
                };
                start_detail_request(world, owner, target, None);
            } else {
                presentation::sync_controls(world, owner);
            }
            true
        },
    ));
}

fn refresh_music_detail(ev: On<TapActivate>, buttons: Query<&RefreshMusicDetail>, mut commands: Commands) {
    let Ok(button) = buttons.get(ev.entity) else { return };
    let entity = button.0;
    commands.queue(move |world: &mut World| {
        let Some(state) = live_detail(world, entity) else {
            return;
        };
        if !can_refresh_detail(state) {
            return;
        }
        let Some(file) = state
            .detail
            .selected_file()
            .filter(|file| file.availability.allows_refresh())
        else {
            return;
        };
        let observation = file.observation;
        start_detail_request(
            world,
            entity,
            MusicFileDetailTarget::Resource(observation.instance_id),
            Some(observation),
        );
    });
}

fn select_music_detail_file(
    ev: On<ui_widget::SelectChanged>,
    selectors: Query<&MusicDetailResourceSelect>,
    mut commands: Commands,
) {
    let Ok(owner) = selectors.get(ev.event_target()) else {
        return;
    };
    let owner = owner.0;
    let value = ev.value.clone();
    commands.queue(move |world: &mut World| {
        let Some(state) = live_detail(world, owner) else {
            return;
        };
        if state.busy {
            return;
        }
        let Some(file) = state
            .detail
            .resources
            .iter()
            .find(|file| file.observation.instance_id.to_string() == value)
        else {
            return;
        };
        let selected = file.observation.instance_id;
        if state.detail.selected_resource == Some(selected) {
            return;
        }
        presentation::action_feedback(world, owner, None);
        if let Some(mut state) = world.get_mut::<MusicDetailState>(owner) {
            state.explicit_file = Some(selected);
        }
        start_detail_request(world, owner, MusicFileDetailTarget::Resource(selected), None);
    });
}

fn on_detail_metadata_updated(ev: On<crate::ui::ui_event::MusicMetadataUpdated>, mut commands: Commands) {
    let update = ev.0.clone();
    commands.queue(move |world: &mut World| reload_affected(world, |id| update.affects(id)));
}

fn reload_affected(world: &mut World, affects: impl Fn(&MusicId) -> bool) {
    let entities: Vec<Entity> = world
        .query::<(Entity, &MusicDetailState)>()
        .iter(world)
        .filter(|(_, state)| {
            !state.unmaterialized_remote
                && (affects(&state.original_id)
                    || affects(&state.detail.catalog_music_id)
                    || affects(&state.detail.music.meta.id)
                    || state
                        .detail
                        .positions
                        .iter()
                        .flat_map(|group| &group.entries)
                        .any(|entry| affects(&entry.music_id))
                    || state.position_preview.iter().any(&affects))
        })
        .map(|(entity, _)| entity)
        .collect();
    for entity in entities {
        if live_detail(world, entity).is_none() {
            continue;
        }
        let Some(mut state) = world.get_mut::<MusicDetailState>(entity) else {
            continue;
        };
        if state.busy {
            state.pending_reload = true;
            continue;
        }
        let target = detail_target(&state);
        start_detail_request(world, entity, target, None);
    }
}

fn start_detail_request(
    world: &mut World,
    entity: Entity,
    target: MusicFileDetailTarget,
    refresh: Option<ResourceObservation>,
) {
    if live_detail(world, entity).is_none_or(|state| state.busy) {
        return;
    }
    clear_resource_deletion_confirmation(world, entity);
    positions::cancel_edit(world, entity);
    if refresh.is_some() {
        presentation::action_feedback(world, entity, None);
    }
    let Some(mut state) = world.get_mut::<MusicDetailState>(entity) else {
        return;
    };
    state.generation += 1;
    let generation = state.generation;
    let original_id = state.original_id.clone();
    state.busy = true;
    presentation::sync_controls(world, entity);
    world
        .commands()
        .trigger(detail_request(entity, generation, target, original_id, refresh));
}

fn detail_request(
    entity: Entity,
    generation: u64,
    target: MusicFileDetailTarget,
    original_id: MusicId,
    refresh: Option<ResourceObservation>,
) -> AsyncTask {
    let original_id = matches!(target, MusicFileDetailTarget::Resource(_)).then_some(original_id);
    AsyncTask::spawn(async move |ivk| {
        let (result, partial) = if let Some(observation) = refresh {
            match ivk
                .refresh_music_metadata(RefreshMusicMetadataInvoke {
                    observation,
                    original_id,
                })
                .await
            {
                Ok(refreshed) => (Ok(refreshed.detail), !refreshed.warnings.is_empty()),
                Err(error) => (Err(error), false),
            }
        } else {
            (
                ivk.get_music_file_detail(GetMusicFileDetailInvoke { target, original_id })
                    .await,
                false,
            )
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            apply_detail_response(world, entity, generation, result, refresh.is_some(), partial)
        });
        Ok(cq)
    })
}

fn apply_detail_response(
    world: &mut World,
    entity: Entity,
    generation: u64,
    result: anyhow::Result<MusicFileDetail>,
    refresh: bool,
    partial: bool,
) {
    if live_detail(world, entity).is_none_or(|state| state.generation != generation) {
        return;
    }
    let playing = world.get::<PlayedFrom>(entity).is_some();
    let Some(mut state) = world.get_mut::<MusicDetailState>(entity) else {
        return;
    };
    state.busy = false;
    let result = result.and_then(|mut detail| {
        // A different quality can have its own catalog member. On opening,
        // use the actual file only within the requested release position.
        // Refreshes must keep that member instead of following later merges.
        let mut member = state.member;
        if playing
            && !state.file_snapshot_known
            && let Some(id) = member
            && let Some(group) = detail
                .positions
                .iter()
                .find(|g| g.entries.iter().any(|e| e.selection.member_id == id))
        {
            let mut matching = group.entries.iter().filter(|e| e.music_id == detail.catalog_music_id);
            if let (Some(actual), None) = (matching.next(), matching.next()) {
                member = Some(actual.selection.member_id);
            }
        }
        anyhow::ensure!(detail.select_member(member), "catalog_selection_changed");
        state.member = member;
        Ok(detail)
    });
    if let Ok(detail) = &result {
        if state.explicit_file.is_some() && state.explicit_file != detail.selected_resource {
            state.explicit_file = None;
        }
        state.detail = detail.clone();
        state.file_snapshot_known = true;
    }
    let reload = state.pending_reload || (refresh && result.is_err());
    state.pending_reload = false;
    let target = detail_target(&state);
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    if result.is_err() {
        if refresh {
            presentation::action_feedback(world, entity, Some("music-detail-refresh-failed"));
        } else {
            presentation::action_feedback(world, entity, Some("music-detail-load-failed"));
            presentation::retry_read(world, entity, true);
        }
    } else if partial {
        world.commands().trigger(ui_widget::controls::toast::ShowToast::warning(
            i18n.t("music-detail-refresh-partial"),
        ));
    }
    presentation::render(world, entity);
    if reload {
        start_detail_request(world, entity, target, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        invoke_sender::InvokeSender,
        plugin::svg_icon::{Icons, ResSvgIcons},
        ui::widget::pooled_card_grid::{PooledCardCover, PooledCardCoverFallback},
    };
    use bevy::{input_focus::InputFocus, text::LineBreak, ui::InteractionDisabled};
    use lianyin_share::structs::invoke::Ivk;
    use lianyin_share::structs::invoke::LocalFileAvailability;
    use tokio::sync::mpsc;

    #[derive(Resource, Default)]
    struct Tasks(Vec<AsyncTask>);
    #[derive(Resource, Default)]
    struct Toasts(Vec<String>);
    fn capture_toast(event: On<ui_widget::ShowToast>, mut toasts: ResMut<Toasts>) {
        toasts.0.push(event.message.clone());
    }
    fn capture(mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>) {
        if let Some(task) = event.0.take() {
            tasks.0.push(AsyncTask(Some(task)));
        }
    }
    fn app() -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            bevy_resvg::prelude::SvgPlugin,
        ));
        app.init_resource::<Assets<Image>>();
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.init_resource::<Toasts>()
            .add_observer(capture_toast)
            .init_resource::<Tasks>()
            .add_observer(capture)
            .init_resource::<InputFocus>()
            .add_plugins((MusicDetailDialogPlugin, ds::OverlayPlugin));
        app.world_mut().spawn(PopupLayer);
        app
    }
    fn open(app: &mut App, music: &Music, remote: bool) {
        app.world_mut().trigger(OpenMusicDetailDialog {
            opener: Entity::PLACEHOLDER,
            music_id: music.meta.id.clone(),
            fallback_meta: music.meta.clone(),
            unmaterialized_remote: remote,
            origin: DetailOrigin::Catalog(None),
        });
        app.world_mut().flush();
    }
    fn take_task(app: &mut App) -> AsyncTask {
        app.world_mut().resource_mut::<Tasks>().0.remove(0)
    }
    fn test_observation(id: &MusicId) -> ResourceObservation {
        ResourceObservation {
            instance_id: serde_json::from_value(serde_json::to_value(id).unwrap()).unwrap(),
            revision: 0,
            file_version: lianyin_share::structs::resource::ResourceFileVersion {
                size: 0,
                modified_ns: None,
            },
        }
    }
    fn test_detail(music: Music, observation: ResourceObservation) -> MusicFileDetail {
        let resources = if music.private.local_path.is_empty() {
            Vec::new()
        } else {
            vec![lianyin_share::structs::invoke::LocalMusicFile {
                cache_origin: None,
                save_to_library: None,
                retention: lianyin_share::structs::resource::ResourceRetention::Managed,
                library_id: None,
                library_name: None,
                observation,
                local_path: music.private.local_path.clone(),
                availability: LocalFileAvailability::Unknown,
            }]
        };
        MusicFileDetail {
            positions: vec![],
            catalog_music_id: music.meta.id.clone(),
            catalog_music: None,
            music,
            selected_resource: (!resources.is_empty()).then_some(observation.instance_id),
            resources,
        }
    }
    async fn respond(task: AsyncTask, id: &MusicId, result: anyhow::Result<Music>, refresh: bool) -> CommandQueue {
        respond_with_warnings(task, id, result, refresh, Vec::new()).await
    }
    async fn respond_with_warnings(
        mut task: AsyncTask,
        id: &MusicId,
        result: anyhow::Result<Music>,
        refresh: bool,
        warnings: Vec<lianyin_share::structs::invoke::MusicMetadataRefreshWarning>,
    ) -> CommandQueue {
        let observation = test_observation(id);
        let result = result.map(|music| test_detail(music, observation));
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        match rx.recv().await.unwrap() {
            Ivk::GetMusicFileDetail(reply, params) => {
                assert!(!refresh);
                assert!(match params.target {
                    MusicFileDetailTarget::Music(actual) => actual == *id,
                    MusicFileDetailTarget::Resource(actual) => actual == observation.instance_id,
                });
                reply.send(result).unwrap();
            }
            Ivk::RefreshMusicMetadata(reply, params) => {
                assert!(refresh);
                assert_eq!(params.observation, observation);
                reply
                    .send(
                        result.map(|detail| lianyin_share::structs::invoke::RefreshMusicMetadataReturn {
                            detail,
                            warnings,
                        }),
                    )
                    .unwrap();
            }
            _ => panic!("unexpected request"),
        }
        run.await.unwrap().unwrap()
    }
    fn button(app: &mut App) -> Entity {
        app.world_mut()
            .query_filtered::<Entity, With<RefreshMusicDetail>>()
            .single(app.world())
            .unwrap()
    }
    fn state(app: &mut App) -> (Entity, Music, bool) {
        let (entity, state) = app
            .world_mut()
            .query::<(Entity, &MusicDetailState)>()
            .single(app.world())
            .unwrap();
        (entity, state.detail.music.clone(), state.busy)
    }

    async fn respond_projection(
        mut task: AsyncTask,
        target: MusicFileDetailTarget,
        original_id: Option<&MusicId>,
        detail: MusicFileDetail,
    ) -> CommandQueue {
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetMusicFileDetail(reply, params) = rx.recv().await.unwrap() else {
            panic!("expected resource detail read")
        };
        assert_eq!(params.original_id.as_ref(), original_id);
        assert_eq!(
            serde_json::to_value(params.target).unwrap(),
            serde_json::to_value(target).unwrap()
        );
        reply.send(Ok(detail)).unwrap();
        run.await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn catalog_correction_detail_reloads_only_for_affected_entries() {
        // T2: exercise the real detail observer and its in-flight reply.
        use crate::ui::ui_event::CatalogPositionsChanged;
        let mut app = app();
        let mut music = Music::default();
        music.meta.id = MusicId::new();
        let id = music.meta.id.clone();
        open(&mut app, &music, false);
        respond(take_task(&mut app), &id, Ok(music.clone()), false)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        app.world_mut().trigger(CatalogPositionsChanged(vec![MusicId::new()]));
        app.world_mut().flush();
        assert!(app.world().resource::<Tasks>().0.is_empty());
        app.world_mut().trigger(CatalogPositionsChanged(vec![id.clone()]));
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
        music.meta.title = "Corrected".into();
        respond(take_task(&mut app), &id, Ok(music), false)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(state(&mut app).1.meta.title, "Corrected");
    }

    #[tokio::test]
    async fn catalog_correction_merge_same_file_submits_only_chosen_entries_and_reloads_on_stale() {
        // T2: only the real detail controls, Invoke and CQ together exercise stale confirmation retirement.
        use lianyin_share::structs::invoke::{
            CatalogEditOutcome, CatalogPositionDetail, CatalogPositionEntry, CatalogPositionSelection,
            CorrectCatalogPositionInvoke,
        };
        use positions::Action;
        fn tap(app: &mut App, matches: impl Fn(&Action) -> bool) -> Entity {
            let world = app.world_mut();
            let (entity, _) = world
                .query::<(Entity, &Action)>()
                .iter(world)
                .find(|(_, a)| matches(a))
                .unwrap();
            world.trigger(TapActivate { entity });
            world.flush();
            entity
        }
        let mut app = app();
        let mut music = Music::default();
        music.meta.id = MusicId::new();
        let id = music.meta.id.clone();
        let mut detail = test_detail(music.clone(), test_observation(&id));
        let selection = |member_id| CatalogPositionSelection {
            member_id,
            revision: format!("v{member_id}"),
        };
        for (member_id, album) in [(1, "Original"), (2, "Live"), (3, "Compilation")] {
            detail.positions.push(CatalogPositionDetail {
                entries: vec![CatalogPositionEntry {
                    selection: selection(member_id),
                    music_id: id.clone(),
                    basis: lianyin_share::structs::resource::ResourceSourceBasis {
                        album: album.into(),
                        ..default()
                    },
                    quality: "FLAC".into(),
                    locations: vec![],
                    save_to_library: None,
                }],
            });
        }
        open(&mut app, &music, false);
        respond_projection(
            take_task(&mut app),
            MusicFileDetailTarget::Music(id.clone()),
            None,
            detail.clone(),
        )
        .await
        .apply(app.world_mut());
        app.world_mut().flush();
        for (response, expected) in [
            (Ok(CatalogEditOutcome::Stale), "catalog-position-stale"),
            (Err(anyhow::anyhow!("write failed")), "catalog-position-failed"),
        ] {
            tap(
                &mut app,
                |a| matches!(a, Action::Merge(source) if source.member_id == 2),
            );
            tap(
                &mut app,
                |a| matches!(a, Action::Keep {group, ..} if group.entries[0].basis.album == "Compilation"),
            );
            assert!(app.world().resource::<Tasks>().0.is_empty());
            let confirm = tap(&mut app, |a| matches!(a, Action::Confirm(_)));
            let (ivk_tx, mut rx) = mpsc::channel(1);
            let run = tokio::spawn(take_task(&mut app).0.unwrap()(InvokeSender { ivk_tx }));
            let Ivk::CorrectCatalogPosition(reply, request) = rx.recv().await.unwrap() else {
                panic!("expected correction")
            };
            assert_eq!(
                request,
                CorrectCatalogPositionInvoke::Merge {
                    source: selection(2),
                    target: selection(3)
                }
            );
            if response.is_err() {
                app.world_mut()
                    .trigger(crate::ui::ui_event::CatalogPositionsChanged(vec![id.clone()]));
                app.world_mut().flush();
            }
            reply.send(response).unwrap();
            run.await.unwrap().unwrap().apply(app.world_mut());
            app.world_mut().flush();
            let message = app.world().resource::<crate::i18n::I18n>().t(expected);
            assert_eq!(app.world_mut().resource_mut::<Toasts>().0.pop(), Some(message));
            respond_projection(
                take_task(&mut app),
                MusicFileDetailTarget::Music(id.clone()),
                None,
                detail.clone(),
            )
            .await
            .apply(app.world_mut());
            app.world_mut().flush();
            app.world_mut().trigger(TapActivate { entity: confirm });
            app.world_mut().flush();
            assert!(app.world().resource::<Tasks>().0.is_empty());
        }
    }

    // T2: the queue member and the local copy are distinct entries of one
    // release position. The actual file must open without retargeting the queue.
    #[tokio::test]
    async fn music_detail_selection_opens_the_playing_copy_of_the_requested_position() {
        use lianyin_share::structs::{
            invoke::{CatalogPositionDetail, CatalogPositionEntry, CatalogPositionSelection},
            music::TrackSelection,
            player_state::{HostFileLocation, HostPlaybackFile},
        };
        let mut app = app();
        let requested = MusicId::new();
        let mut actual = Music::default();
        actual.meta.id = MusicId::new();
        actual.private.local_path = "/synthetic/actual.flac".into();
        let observation = test_observation(&actual.meta.id);
        let mut detail = test_detail(actual.clone(), observation);
        let entry = |music_id, member_id| CatalogPositionEntry {
            music_id,
            selection: CatalogPositionSelection {
                member_id,
                revision: "v".into(),
            },
            basis: default(),
            quality: default(),
            locations: vec![],
            save_to_library: None,
        };
        detail.positions.push(CatalogPositionDetail {
            entries: vec![entry(requested.clone(), 1), entry(actual.meta.id.clone(), 2)],
        });
        app.world_mut().trigger(OpenMusicDetailDialog {
            opener: Entity::PLACEHOLDER,
            music_id: requested.clone(),
            fallback_meta: MusicMeta {
                id: requested.clone(),
                selection: Some(TrackSelection {
                    member_id: 1,
                    members: "1,2".into(),
                }),
                ..default()
            },
            unmaterialized_remote: false,
            origin: DetailOrigin::Playing(Some(HostPlaybackFile::Local {
                instance: observation.instance_id,
                location: HostFileLocation::Folder,
            })),
        });
        app.world_mut().flush();
        respond_projection(
            take_task(&mut app),
            MusicFileDetailTarget::Resource(observation.instance_id),
            Some(&requested),
            detail,
        )
        .await
        .apply(app.world_mut());
        app.world_mut().flush();
        let (root, displayed, _) = state(&mut app);
        assert_eq!(displayed.meta.id, actual.meta.id);
        assert_eq!(displayed.meta.selection.unwrap().member_id, 2);
        assert_eq!(
            app.world().get::<MusicDetailState>(root).unwrap().original_id,
            requested
        );
    }

    #[tokio::test]
    async fn music_detail_selection_and_changed_identity_keep_the_selected_file() {
        // T2: real Select construction/observer, Invoke and metadata invalidation share one instance.
        let mut app = app();
        let mut first = Music::default();
        first.meta.id = MusicId::new();
        let mut second = first.clone();
        second.meta.id = MusicId::new();
        second.meta.title = "File B".into();
        second.private.local_path = "/synthetic/B.flac".into();
        let a = test_observation(&first.meta.id);
        let b = test_observation(&second.meta.id);
        let resources = vec![
            lianyin_share::structs::invoke::LocalMusicFile {
                cache_origin: None,
                save_to_library: None,
                retention: lianyin_share::structs::resource::ResourceRetention::Managed,
                library_id: None,
                library_name: None,
                observation: a,
                local_path: "/synthetic/A.flac".into(),
                availability: LocalFileAvailability::Unknown,
            },
            lianyin_share::structs::invoke::LocalMusicFile {
                cache_origin: None,
                save_to_library: None,
                retention: lianyin_share::structs::resource::ResourceRetention::Managed,
                library_id: None,
                library_name: None,
                observation: b,
                local_path: second.private.local_path.clone(),
                availability: LocalFileAvailability::Unknown,
            },
        ];
        open(&mut app, &first, false);
        let initial = MusicFileDetail {
            positions: vec![],
            catalog_music_id: first.meta.id.clone(),
            catalog_music: None,
            music: first.clone(),
            resources: resources.clone(),
            selected_resource: None,
        };
        respond_projection(
            take_task(&mut app),
            MusicFileDetailTarget::Music(first.meta.id.clone()),
            None,
            initial,
        )
        .await
        .apply(app.world_mut());
        app.world_mut().flush();
        let refresh = button(&mut app);
        assert!(app.world().get::<InteractionDisabled>(refresh).is_some());
        let selector = app
            .world_mut()
            .query_filtered::<Entity, With<MusicDetailResourceSelect>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(ui_widget::SelectChanged {
            source: selector,
            value: b.instance_id.to_string(),
        });
        app.world_mut().flush();
        let selected = MusicFileDetail {
            positions: vec![],
            catalog_music_id: first.meta.id.clone(),
            catalog_music: Some(first.clone()),
            music: second.clone(),
            resources,
            selected_resource: Some(b.instance_id),
        };
        respond_projection(
            take_task(&mut app),
            MusicFileDetailTarget::Resource(b.instance_id),
            Some(&first.meta.id),
            selected,
        )
        .await
        .apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(state(&mut app).1.meta.id, second.meta.id);
        let mut details = app.world_mut().query::<&MusicDetailState>();
        assert_eq!(
            details.single(app.world()).unwrap().detail.display_music().meta.id,
            first.meta.id
        );
        assert!(app.world().get::<InteractionDisabled>(refresh).is_none());
        app.world_mut().trigger(TapActivate { entity: refresh });
        app.world_mut().flush();
        app.world_mut().trigger(crate::ui::ui_event::MusicMetadataUpdated(
            vec![first.meta.clone()].into(),
        ));
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<Tasks>().0.len(),
            1,
            "busy notifications coalesce with the refresh"
        );
        let mut replacement = second.clone();
        replacement.meta.id = MusicId::new();
        replacement.meta.title = "Replacement".into();
        respond(take_task(&mut app), &second.meta.id, Ok(replacement.clone()), true)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            state(&mut app).1.meta.id,
            replacement.meta.id,
            "a resource may legitimately bind a new catalog"
        );
        let mut missing = test_detail(replacement, b);
        missing.resources[0].availability = LocalFileAvailability::Missing;
        respond_projection(
            take_task(&mut app),
            MusicFileDetailTarget::Resource(b.instance_id),
            Some(&first.meta.id),
            missing,
        )
        .await
        .apply(app.world_mut());
        app.world_mut().flush();
        assert!(app.world().get::<InteractionDisabled>(refresh).is_some());
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "File missing")
        );
        assert!(app.world().resource::<Toasts>().0.is_empty());
    }

    #[tokio::test]
    async fn music_detail_refresh_updates_content_and_preserves_it_on_error() {
        let mut app = app();
        let mut old = Music::default();
        old.meta.id = MusicId::new();
        old.meta.title = "Old".into();
        old.private.local_path = format!("/{}file.flac", "long/".repeat(100));
        open(&mut app, &old, false);
        assert!(state(&mut app).2);
        respond(take_task(&mut app), &old.meta.id, Ok(old.clone()), false)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        let refresh = button(&mut app);
        assert!(app.world().get::<InteractionDisabled>(refresh).is_none());
        app.world_mut().trigger(TapActivate { entity: refresh });
        app.world_mut().flush();
        assert!(state(&mut app).2);
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Refreshing…")
        );
        assert!(app.world().get::<InteractionDisabled>(refresh).is_some());
        app.world_mut().trigger(TapActivate { entity: refresh });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
        let mut new = old.clone();
        new.meta.title = "New".into();
        new.meta.cover_hash = "new-cover".into();
        respond_with_warnings(
            take_task(&mut app),
            &old.meta.id,
            Ok(new.clone()),
            true,
            vec![lianyin_share::structs::invoke::MusicMetadataRefreshWarning::LyricsUnavailable],
        )
        .await
        .apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(state(&mut app).1, new);
        assert_eq!(
            app.world().resource::<Toasts>().0,
            vec!["Metadata updated. Some additional information could not be refreshed; you can try again"]
        );
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "partial success does not silently repeat extraction"
        );
        app.world_mut().resource_mut::<Toasts>().0.clear();
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "New")
        );
        assert!(
            app.world_mut()
                .query::<&PooledCardCover>()
                .iter(app.world())
                .any(|cover| cover.cover_hash == "new-cover")
        );
        let path_text = app
            .world_mut()
            .query::<(&Text, &TextLayout)>()
            .iter(app.world())
            .find(|(text, _)| text.0 == old.private.local_path)
            .unwrap();
        assert_eq!(path_text.1.linebreak, LineBreak::WordOrCharacter);
        let shell = app
            .world_mut()
            .query::<&ds::DialogShell>()
            .single(app.world())
            .unwrap()
            .clone();
        let body = app.world().get::<Node>(shell.body).unwrap();
        assert_eq!(body.overflow.y, OverflowAxis::Scroll);
        app.world_mut().trigger(TapActivate { entity: refresh });
        app.world_mut().flush();
        respond(
            take_task(&mut app),
            &old.meta.id,
            Err(anyhow::anyhow!("parse failed")),
            true,
        )
        .await
        .apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(state(&mut app).1, new);
        // A failed mutation resynchronizes the selected resource once; existing
        // content remains visible while that read completes.
        let cover = app
            .world_mut()
            .query::<&PooledCardCover>()
            .single(app.world())
            .unwrap()
            .entity;
        let fallback = app
            .world_mut()
            .query_filtered::<Entity, With<PooledCardCoverFallback>>()
            .single(app.world())
            .unwrap();
        let image = app.world_mut().resource_mut::<Assets<Image>>().add(Image::default());
        app.world_mut().entity_mut(cover).insert(ImageNode::new(image.clone()));
        app.world_mut().entity_mut(fallback).insert(Visibility::Hidden);
        let mut reloaded = new.clone();
        reloaded.meta.cover_hash.clear();
        respond(take_task(&mut app), &old.meta.id, Ok(reloaded), false)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        assert!(!state(&mut app).2);
        assert_ne!(app.world().get::<ImageNode>(cover).unwrap().image, image);
        assert_eq!(app.world().get::<Visibility>(fallback), Some(&Visibility::Inherited));
        assert!(
            app.world_mut()
                .query::<(&Name, &Text, &Node)>()
                .iter(app.world())
                .any(|(name, text, node)| name.as_str() == "track_file_refresh_error"
                    && text.0 == "Could not refresh metadata. Please try again"
                    && node.display != Display::None)
        );
        assert!(app.world().resource::<Toasts>().0.is_empty());
        assert!(app.world().get::<InteractionDisabled>(refresh).is_none());
        app.world_mut().trigger(TapActivate { entity: refresh });
        app.world_mut().flush();
        let task = take_task(&mut app);
        app.world_mut().trigger(ds::RequestClose { source: refresh });
        app.world_mut().flush();
        respond(task, &old.meta.id, Ok(old.clone()), true)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        app.update();
        app.update();
        assert_eq!(
            app.world_mut().query::<&MusicDetailState>().iter(app.world()).count(),
            0
        );
    }
    #[tokio::test]
    async fn music_detail_without_local_file_is_read_only() {
        for (remote, read_failed) in [(true, false), (false, false), (false, true)] {
            let mut app = app();
            let mut music = Music::default();
            music.meta.id = MusicId::new();
            open(&mut app, &music, remote);
            if !remote {
                let result = if read_failed {
                    Err(anyhow::anyhow!("synthetic read failure"))
                } else {
                    Ok(music.clone())
                };
                respond(take_task(&mut app), &music.meta.id, result, false)
                    .await
                    .apply(app.world_mut());
                app.world_mut().flush();
            }
            assert_eq!(state(&mut app).1.meta.id, music.meta.id);
            let app_world = app.world_mut();
            let mut status = app_world.query::<(&Name, &Text)>();
            let has_empty_state = status
                .iter(app_world)
                .any(|(name, text)| name.as_str() == "track_file_availability" && text.0 == "No local audio copies");
            assert_eq!(has_empty_state, !read_failed);
            assert!(app.world().resource::<Tasks>().0.is_empty());
            let refresh = button(&mut app);
            assert!(app.world().get::<InteractionDisabled>(refresh).is_some());
            app.world_mut().trigger(TapActivate { entity: refresh });
            app.world_mut().flush();
            assert!(app.world().resource::<Tasks>().0.is_empty());
        }
    }
    #[tokio::test]
    async fn resource_file_delete_dialog_confirms_exact_observation_and_installs_result() {
        // T2: mounted dialog button, actual TapActivate observer, generated Invoke,
        // and detail installation. Pure state tests cannot detect missing wiring.
        let mut app = app();
        let mut music = Music::default();
        music.meta.id = MusicId::new();
        music.meta.title = "Keep metadata".into();
        music.private.local_path = "/synthetic/copy.wav".into();
        open(&mut app, &music, false);
        respond(take_task(&mut app), &music.meta.id, Ok(music.clone()), false)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        let delete = app
            .world_mut()
            .query_filtered::<Entity, With<DeleteMusicDetail>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(TapActivate { entity: delete });
        app.world_mut().flush();
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "first activation only confirms intent"
        );
        let first_confirm = app
            .world_mut()
            .query_filtered::<Entity, With<ConfirmResourceDeletion>>()
            .single(app.world())
            .unwrap();
        let cancel = app
            .world_mut()
            .query_filtered::<Entity, With<CancelResourceDeletion>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(TapActivate { entity: cancel });
        app.world_mut().flush();
        assert!(app.world().get_entity(first_confirm).is_err());
        assert!(app.world().resource::<Tasks>().0.is_empty());

        app.world_mut().trigger(TapActivate { entity: delete });
        app.world_mut().flush();
        let stale_confirm = app
            .world_mut()
            .query_filtered::<Entity, With<ConfirmResourceDeletion>>()
            .single(app.world())
            .unwrap();
        let (owner, _, _) = state(&mut app);
        // Selecting/re-reading a resource revokes the previous observation's consent.
        start_detail_request(
            app.world_mut(),
            owner,
            MusicFileDetailTarget::Music(music.meta.id.clone()),
            None,
        );
        app.world_mut().flush();
        assert!(app.world().get_entity(stale_confirm).is_err());
        respond(take_task(&mut app), &music.meta.id, Ok(music.clone()), false)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        assert!(app.world().resource::<Tasks>().0.is_empty());

        app.world_mut().trigger(TapActivate { entity: delete });
        app.world_mut().flush();
        let confirm = app
            .world_mut()
            .query_filtered::<Entity, With<ConfirmResourceDeletion>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(TapActivate { entity: confirm });
        app.world_mut().flush();
        let mut task = take_task(&mut app);
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::DeleteMusicResourceFile(reply, request) = rx.recv().await.unwrap() else {
            panic!("expected exact file delete")
        };
        assert_eq!(request.observation, test_observation(&music.meta.id));
        let mut detail = test_detail(music.clone(), request.observation);
        detail.resources.clear();
        detail.selected_resource = None;
        reply
            .send(Ok(lianyin_share::structs::invoke::DeleteMusicResourceFileReturn {
                outcome: lianyin_share::structs::invoke::ResourceFileDeleteOutcome::Deleted,
                deleted_bytes: 44,
                detail: Some(detail),
            }))
            .unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        let (entity, installed, busy) = state(&mut app);
        assert_eq!(installed.meta.title, "Keep metadata");
        assert!(!busy);
        assert!(
            app.world()
                .get::<MusicDetailState>(entity)
                .unwrap()
                .detail
                .resources
                .is_empty()
        );
        assert!(app.world().get::<InteractionDisabled>(delete).is_some());
        assert!(
            app.world()
                .resource::<Toasts>()
                .0
                .iter()
                .any(|message| message == "The selected file was deleted.")
        );
    }
    #[tokio::test]
    async fn resource_file_delete_missing_row_rereads_remaining_copy_and_preserves_it_on_reload_failure() {
        // T2: the actual dialog observers and generated Invoke handoff must
        // request authoritative music detail when the deleted row has no owner.
        let mut app = app();
        let mut music = Music::default();
        music.meta.id = MusicId::new();
        music.private.local_path = "/synthetic/a.wav".into();
        open(&mut app, &music, false);
        respond(take_task(&mut app), &music.meta.id, Ok(music.clone()), false)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        let original = test_observation(&music.meta.id);
        let remaining = test_observation(&MusicId::new());
        music.private.local_path = "/synthetic/b.wav".into();
        let remaining_detail = test_detail(music.clone(), remaining);
        for (expected, reload_succeeds) in [(original, true), (remaining, false)] {
            let delete = app
                .world_mut()
                .query_filtered::<Entity, With<DeleteMusicDetail>>()
                .single(app.world())
                .unwrap();
            app.world_mut().trigger(TapActivate { entity: delete });
            app.world_mut().flush();
            assert!(app.world().resource::<Tasks>().0.is_empty());
            let confirm = app
                .world_mut()
                .query_filtered::<Entity, With<ConfirmResourceDeletion>>()
                .single(app.world())
                .unwrap();
            app.world_mut().trigger(TapActivate { entity: confirm });
            app.world_mut().flush();
            let mut task = take_task(&mut app);
            let (ivk_tx, mut rx) = mpsc::channel(1);
            let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            let Ivk::DeleteMusicResourceFile(reply, request) = rx.recv().await.unwrap() else {
                panic!("expected exact deletion");
            };
            assert_eq!(request.observation, expected);
            reply
                .send(Ok(lianyin_share::structs::invoke::DeleteMusicResourceFileReturn {
                    outcome: lianyin_share::structs::invoke::ResourceFileDeleteOutcome::AlreadyMissing,
                    deleted_bytes: 0,
                    detail: None,
                }))
                .unwrap();
            let Ivk::GetMusicFileDetail(reply, request) = rx.recv().await.unwrap() else {
                panic!("missing row must reread music, not delete another copy");
            };
            assert!(matches!(request.target, MusicFileDetailTarget::Music(id) if id == music.meta.id));
            reply
                .send(if reload_succeeds {
                    Ok(remaining_detail.clone())
                } else {
                    Err(anyhow::anyhow!("detail reread failed"))
                })
                .unwrap();
            run.await.unwrap().unwrap().apply(app.world_mut());
            app.world_mut().flush();
            let (entity, _, busy) = state(&mut app);
            assert!(!busy);
            let detail = &app.world().get::<MusicDetailState>(entity).unwrap().detail;
            assert_eq!(detail.resources.len(), 1);
            assert_eq!(detail.selected_file().unwrap().observation, remaining);
            assert_eq!(detail.selected_file().unwrap().local_path, "/synthetic/b.wav");
            assert!(app.world().resource::<Tasks>().0.is_empty());
        }
        let failure = app
            .world()
            .resource::<crate::i18n::I18n>()
            .t("music-detail-load-failed");
        let world = app.world_mut();
        assert!(
            world
                .query::<(&Name, &Text)>()
                .iter(world)
                .any(|(name, text)| { name.as_str() == "track_file_refresh_error" && text.0 == failure })
        );
    }
}

fn delete_music_detail(ev: On<TapActivate>, buttons: Query<&DeleteMusicDetail>, mut commands: Commands) {
    let Ok(button) = buttons.get(ev.entity) else { return };
    let entity = button.0;
    commands.queue(move |world: &mut World| {
        let Some(state) = live_detail(world, entity) else {
            return;
        };
        if state.busy {
            return;
        }
        let Some(file) = state.detail.selected_file() else {
            return;
        };
        let observation = file.observation;
        clear_resource_deletion_confirmation(world, entity);
        presentation::action_feedback(world, entity, None);
        presentation::confirm_deletion(world, entity, observation);
    });
}

fn clear_resource_deletion_confirmation(world: &mut World, owner: Entity) {
    let Some(state) = world.get::<MusicDetailState>(owner) else {
        return;
    };
    let host = state.view.confirmation;
    let delete = state.view.delete;
    ui_widget::focus::leave_subtree(world, host, delete);
    world.entity_mut(host).despawn_children();
    ui_widget::focus::set_display(world, host, Display::None, delete);
}

fn cancel_resource_deletion(ev: On<TapActivate>, buttons: Query<&CancelResourceDeletion>, mut commands: Commands) {
    let Ok(button) = buttons.get(ev.entity) else {
        return;
    };
    let owner = button.0;
    commands.queue(move |world: &mut World| clear_resource_deletion_confirmation(world, owner));
}

fn confirm_resource_deletion(ev: On<TapActivate>, buttons: Query<&ConfirmResourceDeletion>, mut commands: Commands) {
    let Ok(button) = buttons.get(ev.entity) else {
        return;
    };
    let entity = button.owner;
    let observation = button.observation;
    let confirmation = ev.entity;
    commands.queue(move |world: &mut World| {
        if world.get::<ConfirmResourceDeletion>(confirmation).is_none() {
            return;
        }
        let valid = live_detail(world, entity).is_some_and(|state| {
            !state.busy
                && state
                    .detail
                    .selected_file()
                    .is_some_and(|file| file.observation == observation)
        });
        clear_resource_deletion_confirmation(world, entity);
        if !valid {
            return;
        }
        let Some(mut state) = world.get_mut::<MusicDetailState>(entity) else {
            return;
        };
        state.generation += 1;
        let generation = state.generation;
        let music_id = state.original_id.clone();
        state.busy = true;
        presentation::sync_controls(world, entity);
        world.commands().trigger(AsyncTask::spawn(async move |ivk| {
            let result = ivk
                .delete_music_resource_file(lianyin_share::structs::invoke::DeleteMusicResourceFileInvoke {
                    observation,
                })
                .await;
            let result = match result {
                Ok(result) => {
                    let detail = match result.detail {
                        Some(detail) => Ok(detail),
                        None => {
                            ivk.get_music_file_detail(GetMusicFileDetailInvoke {
                                target: MusicFileDetailTarget::Music(music_id),
                                original_id: None,
                            })
                            .await
                        }
                    };
                    Ok((result.outcome, detail))
                }
                Err(error) => Err(error),
            };
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                let Some(state) = live_detail(world, entity).filter(|state| state.generation == generation) else {
                    return;
                };
                match result {
                    Ok((outcome, detail)) => {
                        use lianyin_share::structs::invoke::ResourceFileDeleteOutcome::*;
                        let cleared_cache = state.detail.selected_file().is_some_and(|file| {
                            file.retention == lianyin_share::structs::resource::ResourceRetention::Cache
                        });
                        let close_cache = cleared_cache && state.view.cache_entry;
                        let close = state.view.close;
                        let key = match outcome {
                            Deleted if cleared_cache => "music-detail-cache-cleared",
                            Deleted => "music-detail-delete-deleted",
                            AlreadyMissing => "music-detail-delete-missing",
                            Changed => "music-detail-delete-changed",
                            Busy => "music-detail-delete-busy",
                            Failed => "music-detail-delete-failed",
                        };
                        if matches!(outcome, Deleted | AlreadyMissing) {
                            let message = world.resource::<crate::i18n::I18n>().t(key);
                            world.commands().trigger(if matches!(outcome, Deleted) {
                                ui_widget::ShowToast::success(message)
                            } else {
                                ui_widget::ShowToast::warning(message)
                            });
                            if close_cache {
                                world.trigger(ds::RequestClose { source: close });
                                return;
                            }
                        } else {
                            presentation::action_feedback(world, entity, Some(key));
                        }
                        apply_detail_response(world, entity, generation, detail, false, false);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Unable to delete the selected music file");
                        let detail = state.detail.clone();
                        presentation::action_feedback(world, entity, Some("music-detail-delete-failed"));
                        apply_detail_response(world, entity, generation, Ok(detail), false, false);
                    }
                }
            });
            Ok(cq)
        }));
    });
}
