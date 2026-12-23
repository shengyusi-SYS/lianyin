mod loading;
mod sharing;
pub(crate) use sharing::on_ml_share_toggle;

use bevy::{
    asset::RenderAssetUsages,
    ecs::spawn::{Spawn, SpawnableList},
    ecs::world::CommandQueue,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    ui::{FlexWrap, InteractionDisabled},
    ui_widgets::Activate,
};
use lianyin_share::structs::{
    filesystem::{BrowserFilter, BrowserSelectionMode},
    invoke::{
        CloneFromFavoriteInvoke, CloneRemoteMusiclistInvoke, ExportMusiclistM3u8ErrorKind, ExportMusiclistM3u8Invoke,
        ExportMusiclistM3u8Return, FavoriteRemoteMusiclistInvoke, GetMusiclistInvoke, GetRemoteMusiclistDetailInvoke,
        InvokeSenderTrait, SyncFavoritedMusiclistInvoke, UnfavoriteMusiclistInvoke, UpdateMusiclistInvoke,
    },
    music_list::MusicList,
    sharing::{
        AvailabilityState, ContentSyncState, FavoriteAccessState, FavoriteSourceState, FavoritedSyncMetaDto,
        SubscriptionState, SyncErrorKind,
    },
};
use std::collections::{HashMap, HashSet};
use ui_widget::design_system::{ButtonKind, labelled_button};
use ui_widget::{ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, controls::toast::ShowToast, tokens};

use crate::{
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::{
        popup::PopupLayer,
        view::musiclists::{
            MlShareSwitch,
            favorite_sync_projection::{
                FavoriteContentSyncProjection, favorite_content_sync_projection, track_resolution_is_complete,
            },
        },
        widget::folder_browser::{BrowserSelected, OpenPathBrowser, PathBrowserPurpose},
        widget::pooled_card_grid::{PooledCardCover, PooledCardCoverFallback, RemoteCoverContext},
    },
};

#[derive(Event, Clone)]
pub(crate) struct OpenMusiclistDetailDialog {
    pub(crate) target: MusiclistDetailDialogTarget,
}

#[derive(Clone)]
pub(crate) enum MusiclistDetailDialogTarget {
    Local {
        musiclist_id: String,
        musiclist_name: String,
    },
    Favorited {
        musiclist_id: String,
        musiclist_name: String,
    },
    Remote {
        endpoint_id: String,
        display_name: String,
        musiclist_id: String,
        musiclist_name: String,
        loaded_detail: Option<LoadedRemoteMusiclistDetail>,
    },
}

#[derive(Clone)]
pub(crate) struct LoadedRemoteMusiclistDetail {
    pub(crate) musiclist: MusicList,
    pub(crate) revision_id: String,
    pub(crate) resolved_cover_hash: String,
}

#[derive(Component)]
struct DetailNameInput;

#[derive(Component)]
struct DetailDescriptionInput;

#[derive(Component)]
struct DetailNoteInput;

#[derive(Component)]
struct DetailCoverSelectButton;

#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingMusiclistCoverPath(String);

#[derive(Component)]
pub(crate) struct MusiclistCoverPreview {
    musiclist_id: String,
}

#[derive(Component)]
pub(crate) struct PendingMusiclistCoverPreview {
    path: String,
    image: Handle<Image>,
}

const MUSICLIST_COVER_PREVIEW_MAX_DIMENSION: u32 = 512;

#[derive(Component)]
pub(crate) struct MusiclistDetailDialogTabBar;

#[derive(Component, Clone)]
pub(crate) struct MusiclistDetailDialogContent {
    tab_bar: Entity,
    data: DetailDialogData,
}

#[derive(Component)]
pub(crate) struct MusiclistDetailDialogSection;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailSection {
    Basic,
    Sharing,
    Favorite,
}

#[derive(Clone)]
enum DetailDialogData {
    Local {
        musiclist: MusicList,
        can_rename: bool,
        can_delete: bool,
        name_owner: Option<String>,
    },
    Favorited {
        musiclist: MusicList,
    },
    Remote {
        endpoint_id: String,
        display_name: String,
        remote_musiclist_id: String,
        musiclist: MusicList,
        revision_id: String,
        resolved_cover_hash: String,
    },
}

#[derive(Resource, Default)]
pub(crate) struct MusiclistDetailDialogState {
    generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MusiclistDetailSaveInFlight {
    button_entity: Entity,
    token: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MusiclistDetailSaveGuard {
    musiclist_id: String,
    button_entity: Entity,
    token: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MusiclistDetailUnfavoriteGuard {
    dialog_entity: Entity,
    button_entity: Entity,
}

#[derive(Resource)]
pub(crate) struct MusiclistDetailSaveState {
    in_flight: HashMap<String, MusiclistDetailSaveInFlight>,
    next_token: u64,
}

impl Default for MusiclistDetailSaveState {
    fn default() -> Self {
        Self {
            in_flight: HashMap::new(),
            next_token: 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DetailDialogActionKey {
    Export { musiclist_id: String },
    SyncFavorited { musiclist_id: String },
    CloneFromFavorite { musiclist_id: String },
    Unfavorite { musiclist_id: String },
    RemoteFavorite { endpoint_id: String, musiclist_id: String },
    RemoteClone { endpoint_id: String, musiclist_id: String },
}

#[derive(Component)]
struct ExportMusiclistButton;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ExportClickAction {
    Invoke { destination_directory: Option<String> },
    Browse,
}

fn export_click_action(is_android: bool) -> ExportClickAction {
    if is_android {
        ExportClickAction::Invoke {
            destination_directory: None,
        }
    } else {
        ExportClickAction::Browse
    }
}

fn export_button_observer(musiclist_id: String, i18n: crate::i18n::I18n, _is_android: bool) -> impl Bundle {
    bevy::ui_widgets::observe(
        move |_ev: On<Activate>,
              mut commands: Commands,
              mut action_state: ResMut<MusiclistDetailActionState>,
              #[cfg(target_os = "ios")] windows: Query<
            &bevy::window::RawHandleWrapper,
            With<bevy::window::PrimaryWindow>,
        >| {
            let key = DetailDialogActionKey::Export {
                musiclist_id: musiclist_id.clone(),
            };
            if action_state.in_flight.contains(&key) {
                return;
            }
            #[cfg(target_os = "ios")]
            {
                let Ok(window) = windows.single() else {
                    commands.trigger(ShowToast::warning(i18n.t("musiclist-export-failed")));
                    return;
                };
                if try_begin_detail_action(&mut action_state, key) {
                    commands.trigger(ios_export_musiclist_task(
                        musiclist_id.clone(),
                        i18n.clone(),
                        window.clone(),
                    ));
                }
            }
            #[cfg(not(target_os = "ios"))]
            match export_click_action(_is_android) {
                ExportClickAction::Invoke { destination_directory } => {
                    if !try_begin_detail_action(&mut action_state, key) {
                        return;
                    }
                    commands.trigger(export_musiclist_task(
                        musiclist_id.clone(),
                        destination_directory,
                        i18n.clone(),
                    ));
                }
                ExportClickAction::Browse => commands.trigger(OpenPathBrowser {
                    purpose: PathBrowserPurpose::ExportMusiclist {
                        musiclist_id: musiclist_id.clone(),
                    },
                    mode: lianyin_share::structs::filesystem::BrowserSelectionMode::Directory,
                    filter: None,
                }),
            }
        },
    )
}

fn cover_select_button_observer(musiclist_id: String) -> impl Bundle {
    bevy::ui_widgets::observe(move |_ev: On<Activate>, mut commands: Commands| {
        commands.trigger(OpenPathBrowser {
            purpose: PathBrowserPurpose::MusiclistCover {
                musiclist_id: musiclist_id.clone(),
            },
            mode: BrowserSelectionMode::File,
            filter: Some(BrowserFilter {
                allowed_extensions: vec![
                    "jpg".to_string(),
                    "jpeg".to_string(),
                    "png".to_string(),
                    "webp".to_string(),
                ],
            }),
        });
    })
}

#[derive(Resource, Default)]
pub(crate) struct MusiclistDetailActionState {
    in_flight: HashSet<DetailDialogActionKey>,
}

fn is_current_generation(world: &World, generation: u64) -> bool {
    world
        .get_resource::<MusiclistDetailDialogState>()
        .is_some_and(|state| state.generation == generation)
}

pub(crate) fn remote_clone_notice(i18n: &crate::i18n::I18n, complete: bool) -> ShowToast {
    if complete {
        ShowToast::success(i18n.t("musiclist-clone-success")).duration_ms(4000)
    } else {
        ShowToast::warning(i18n.t("musiclist-clone-failed")).duration_ms(5000)
    }
}

// The existing content component owns the draft across section rebuilds.
fn read_detail_draft(world: &World, content: Entity) -> Option<DetailDialogData> {
    let mut data = world.get::<MusiclistDetailDialogContent>(content)?.data.clone();
    let musiclist = match &mut data {
        DetailDialogData::Local { musiclist, .. } | DetailDialogData::Favorited { musiclist } => musiclist,
        DetailDialogData::Remote { .. } => return Some(data),
    };
    let mut descendants = vec![content];
    while let Some(entity) = descendants.pop() {
        if let Some(children) = world.get::<Children>(entity) {
            descendants.extend(children.iter());
        }
        if let Some(value) = world.get::<ui_widget::TextInputValue>(entity) {
            if world.get::<DetailNameInput>(entity).is_some() {
                musiclist.name = value.0.clone();
            } else if world.get::<DetailDescriptionInput>(entity).is_some() {
                musiclist.description = value.0.clone();
            } else if world.get::<DetailNoteInput>(entity).is_some() {
                musiclist.note = value.0.clone();
            }
        }
    }
    Some(data)
}

fn normalized_detail_draft(
    data: &DetailDialogData,
) -> Option<Result<MusicList, lianyin_share::user_text::UserTextValidationError>> {
    Some(match data {
        DetailDialogData::Local {
            musiclist, can_rename, ..
        } => apply_edit_inputs(
            musiclist.clone(),
            can_rename.then(|| musiclist.name.clone()),
            Some(musiclist.description.clone()),
            Some(musiclist.note.clone()),
        ),
        DetailDialogData::Favorited { musiclist } => apply_note_input(musiclist.clone(), Some(musiclist.note.clone())),
        DetailDialogData::Remote { .. } => return None,
    })
}

fn detail_content_for_button(world: &World, button: Entity) -> Option<Entity> {
    let mut dialog = button;
    while world.get::<ui_widget::DialogOverlay>(dialog).is_none() {
        dialog = world.get::<ChildOf>(dialog)?.parent();
    }
    let mut descendants = vec![dialog];
    while let Some(entity) = descendants.pop() {
        if world.get::<MusiclistDetailDialogContent>(entity).is_some() {
            return Some(entity);
        }
        if let Some(children) = world.get::<Children>(entity) {
            descendants.extend(children.iter());
        }
    }
    None
}

fn submit_detail_save(world: &mut World, button: Entity, i18n: crate::i18n::I18n) {
    let Some(content) = detail_content_for_button(world, button) else {
        return;
    };
    let Some(data) = read_detail_draft(world, content) else {
        return;
    };
    let Some(updated) = normalized_detail_draft(&data) else {
        return;
    };
    let updated = match updated {
        Ok(updated) => updated,
        Err(_) => {
            crate::ui::widget::user_text_input::show_invalid_warning(&mut world.commands(), &i18n);
            return;
        }
    };
    let cover = world
        .get::<PendingMusiclistCoverPath>(content)
        .map(|path| path.0.clone());
    let Some(mut draft) = world.get_mut::<MusiclistDetailDialogContent>(content) else {
        return;
    };
    draft.data = data;
    let Some(guard) = try_begin_save_musiclist(
        &mut world.resource_mut::<MusiclistDetailSaveState>(),
        updated.id.clone(),
        button,
    ) else {
        return;
    };
    world.entity_mut(button).insert(InteractionDisabled);
    world
        .commands()
        .trigger(save_musiclist_task(updated, cover, guard, i18n));
}

fn detail_save_button_observer(i18n: crate::i18n::I18n) -> impl Bundle {
    bevy::ui_widgets::observe(move |event: On<Activate>, mut commands: Commands| {
        let button = event.entity;
        let i18n = i18n.clone();
        commands.queue(move |world: &mut World| submit_detail_save(world, button, i18n));
    })
}

fn apply_edit_inputs(
    mut musiclist: MusicList,
    name: Option<String>,
    description: Option<String>,
    note: Option<String>,
) -> Result<MusicList, lianyin_share::user_text::UserTextValidationError> {
    if let Some(name) = name {
        musiclist.name = lianyin_share::user_text::normalize_required_name(&name)?;
    }
    if let Some(description) = description {
        musiclist.description = lianyin_share::user_text::normalize_description(&description)?;
    }
    apply_note_input(musiclist, note)
}

fn apply_note_input(
    mut musiclist: MusicList,
    note: Option<String>,
) -> Result<MusicList, lianyin_share::user_text::UserTextValidationError> {
    if let Some(note) = note {
        musiclist.note = lianyin_share::user_text::normalize_note(&note)?;
    }
    Ok(musiclist)
}

fn try_begin_save_musiclist(
    save_state: &mut MusiclistDetailSaveState,
    musiclist_id: String,
    button_entity: Entity,
) -> Option<MusiclistDetailSaveGuard> {
    if save_state.in_flight.contains_key(&musiclist_id) {
        return None;
    }
    let token = save_state.next_token;
    save_state.next_token = save_state.next_token.wrapping_add(1).max(1);
    save_state.in_flight.insert(
        musiclist_id.clone(),
        MusiclistDetailSaveInFlight { button_entity, token },
    );
    Some(MusiclistDetailSaveGuard {
        musiclist_id,
        button_entity,
        token,
    })
}

fn finish_save_state_if_current(world: &mut World, guard: &MusiclistDetailSaveGuard) -> bool {
    let Some(mut save_state) = world.get_resource_mut::<MusiclistDetailSaveState>() else {
        return false;
    };
    let is_current = save_state
        .in_flight
        .get(&guard.musiclist_id)
        .is_some_and(|in_flight| in_flight.button_entity == guard.button_entity && in_flight.token == guard.token);
    if is_current {
        save_state.in_flight.remove(&guard.musiclist_id);
    }
    is_current
}

fn submitted_draft_is_current(
    world: &mut World,
    button: Entity,
    submitted: &MusicList,
    submitted_cover: Option<&str>,
) -> bool {
    let Some(content) = detail_content_for_button(world, button) else {
        return false;
    };
    // The picker is a sibling under PopupLayer; its unfinished choice is not yet a draft field.
    if world
        .query_filtered::<Option<&Visibility>, With<crate::ui::widget::folder_browser::FolderBrowserOverlay>>()
        .iter(world)
        .any(|visibility| visibility != Some(&Visibility::Hidden))
    {
        return false;
    }
    let cover = world
        .get::<PendingMusiclistCoverPath>(content)
        .map(|path| path.0.as_str());
    cover == submitted_cover
        && read_detail_draft(world, content)
            .as_ref()
            .and_then(normalized_detail_draft)
            .is_some_and(|result| {
                result.is_ok_and(|current| {
                    current.name == submitted.name
                        && current.description == submitted.description
                        && current.note == submitted.note
                })
            })
}

fn finish_save_musiclist_success(world: &mut World, guard: MusiclistDetailSaveGuard, close_dialog: bool) {
    if !finish_save_state_if_current(world, &guard) {
        return;
    }
    world
        .commands()
        .trigger(crate::ui::widget::music_item_menu::MusiclistRefreshRequested {
            musiclist_id: guard.musiclist_id,
        });
    if world.get_entity(guard.button_entity).is_ok() {
        if close_dialog {
            world.commands().trigger(ui_widget::RequestDialogClose {
                entity: guard.button_entity,
            });
        } else {
            world.entity_mut(guard.button_entity).remove::<InteractionDisabled>();
            let message = world
                .resource::<crate::i18n::I18n>()
                .t("musiclist-detail-save-continue");
            world.commands().trigger(ShowToast::success(message));
        }
    }
}

fn finish_save_musiclist_failure(world: &mut World, guard: MusiclistDetailSaveGuard, i18n: &crate::i18n::I18n) {
    if !finish_save_state_if_current(world, &guard) {
        return;
    }
    if let Ok(mut entity) = world.get_entity_mut(guard.button_entity) {
        entity.remove::<InteractionDisabled>();
    }
    world
        .commands()
        .trigger(ShowToast::warning(i18n.t("musiclist-detail-save-failed")).duration_ms(5000));
}

fn try_begin_detail_action(action_state: &mut MusiclistDetailActionState, key: DetailDialogActionKey) -> bool {
    action_state.in_flight.insert(key)
}

fn finish_detail_action(world: &mut World, button_entity: Entity, key: &DetailDialogActionKey) {
    if let Some(mut action_state) = world.get_resource_mut::<MusiclistDetailActionState>() {
        action_state.in_flight.remove(key);
    }
    if let Ok(mut entity) = world.get_entity_mut(button_entity) {
        entity.remove::<InteractionDisabled>();
    }
}

fn finish_export_action(world: &mut World, key: &DetailDialogActionKey) -> bool {
    world
        .get_resource_mut::<MusiclistDetailActionState>()
        .is_some_and(|mut state| state.in_flight.remove(key))
}

fn export_failure_message_key(kind: &ExportMusiclistM3u8ErrorKind) -> &'static str {
    match kind {
        ExportMusiclistM3u8ErrorKind::MusiclistNotExportable => "musiclist-export-not-exportable",
        ExportMusiclistM3u8ErrorKind::DestinationRequired => "musiclist-export-destination-required",
        ExportMusiclistM3u8ErrorKind::DestinationNotAllowed => "musiclist-export-destination-not-allowed",
        ExportMusiclistM3u8ErrorKind::DestinationUnavailable => "musiclist-export-destination-unavailable",
        ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable => "musiclist-export-safe-filename-unavailable",
        ExportMusiclistM3u8ErrorKind::FileCommitFailed => "musiclist-export-file-commit-failed",
    }
}

fn apply_export_completion(
    world: &mut World,
    key: &DetailDialogActionKey,
    i18n: &crate::i18n::I18n,
    result: anyhow::Result<ExportMusiclistM3u8Return>,
) {
    if !finish_export_action(world, key) {
        return;
    }
    let toast = match result {
        Ok(ExportMusiclistM3u8Return::Success(result)) => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("path", result.output_path);
            if result.excluded_entries == 0 {
                ShowToast::success(i18n.t_args("musiclist-export-success", &args)).duration_ms(4000)
            } else {
                args.set("count", i64::from(result.excluded_entries));
                ShowToast::success(i18n.t_args("musiclist-export-partial-success", &args)).duration_ms(5000)
            }
        }
        Ok(ExportMusiclistM3u8Return::Failure(kind)) => {
            ShowToast::warning(i18n.t(export_failure_message_key(&kind))).duration_ms(5000)
        }
        Err(_) => {
            tracing::warn!("Musiclist export invoke failed");
            ShowToast::warning(i18n.t("musiclist-export-failed")).duration_ms(5000)
        }
    };
    world.commands().trigger(toast);
}

fn export_musiclist_task(
    musiclist_id: String,
    destination_directory: Option<String>,
    i18n: crate::i18n::I18n,
) -> AsyncTask {
    let key = DetailDialogActionKey::Export {
        musiclist_id: musiclist_id.clone(),
    };
    AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .export_musiclist_m3u8(ExportMusiclistM3u8Invoke {
                musiclist_id,
                destination_directory,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| apply_export_completion(world, &key, &i18n, result));
        Ok(cq)
    })
}

#[cfg(target_os = "ios")]
fn ios_export_musiclist_task(
    musiclist_id: String,
    i18n: crate::i18n::I18n,
    window: bevy::window::RawHandleWrapper,
) -> AsyncTask {
    let key = DetailDialogActionKey::Export {
        musiclist_id: musiclist_id.clone(),
    };
    AsyncTask::spawn(async move |ivk| {
        let result = async {
            let directory = tempfile::tempdir()?;
            let generated = ivk
                .export_musiclist_m3u8(ExportMusiclistM3u8Invoke {
                    musiclist_id,
                    destination_directory: Some(directory.path().to_string_lossy().into_owned()),
                })
                .await?;
            match generated {
                ExportMusiclistM3u8Return::Success(success) => {
                    let completed = crate::plugin::ios_files::share_file(
                        window,
                        directory,
                        std::path::PathBuf::from(&success.output_path),
                    )
                    .await?;
                    Ok(completed.then_some(ExportMusiclistM3u8Return::Success(success)))
                }
                failure => Ok(Some(failure)),
            }
        }
        .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| match result {
            Ok(None) => {
                finish_export_action(world, &key);
            }
            Ok(Some(ExportMusiclistM3u8Return::Success(success))) => {
                if !finish_export_action(world, &key) {
                    return;
                }
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("count", i64::from(success.excluded_entries));
                let message = if success.excluded_entries == 0 {
                    i18n.t("ios-musiclist-export-complete")
                } else {
                    i18n.t_args("ios-musiclist-export-partial", &args)
                };
                world.trigger(ShowToast::success(message).duration_ms(5000));
            }
            Ok(Some(failure)) => apply_export_completion(world, &key, &i18n, Ok(failure)),
            Err(error) => apply_export_completion(world, &key, &i18n, Err(error)),
        });
        Ok(queue)
    })
}

pub(crate) fn on_export_directory_selected(
    ev: On<BrowserSelected>,
    mut commands: Commands,
    mut action_state: ResMut<MusiclistDetailActionState>,
    i18n: Res<crate::i18n::I18n>,
) {
    let BrowserSelected::Directory {
        purpose: PathBrowserPurpose::ExportMusiclist { musiclist_id },
        path,
    } = &*ev
    else {
        return;
    };
    let key = DetailDialogActionKey::Export {
        musiclist_id: musiclist_id.clone(),
    };
    if !try_begin_detail_action(&mut action_state, key) {
        return;
    }
    commands.trigger(export_musiclist_task(
        musiclist_id.clone(),
        Some(path.clone()),
        i18n.clone(),
    ));
}

fn load_musiclist_cover_preview(path: &str) -> anyhow::Result<Image> {
    let data = std::fs::read(path).map_err(|_| anyhow::anyhow!("failed to read selected cover preview"))?;
    let mut decoded =
        image::load_from_memory(&data).map_err(|_| anyhow::anyhow!("failed to decode selected cover preview"))?;
    let (width, height) = (decoded.width(), decoded.height());
    if width.max(height) > MUSICLIST_COVER_PREVIEW_MAX_DIMENSION {
        decoded = decoded.resize(
            MUSICLIST_COVER_PREVIEW_MAX_DIMENSION,
            MUSICLIST_COVER_PREVIEW_MAX_DIMENSION,
            image::imageops::FilterType::Lanczos3,
        );
    }
    let rgba = decoded.into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba.into_raw(),
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    ))
}

fn musiclist_cover_preview_task(content_entity: Entity, preview_entity: Entity, path: String) -> AsyncTask {
    AsyncTask::spawn(async move |_ivk| {
        let load_path = path.clone();
        let image = tokio::task::spawn_blocking(move || load_musiclist_cover_preview(&load_path))
            .await
            .map_err(|_| anyhow::anyhow!("selected cover preview task failed"))??;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let is_current = world
                .get::<PendingMusiclistCoverPath>(content_entity)
                .is_some_and(|pending| pending.0 == path);
            if !is_current || world.get::<ImageNode>(preview_entity).is_none() {
                return;
            }

            let Some(mut images) = world.get_resource_mut::<Assets<Image>>() else {
                return;
            };
            let handle = images.add(image);
            if let Some(mut image_node) = world.get_mut::<ImageNode>(preview_entity) {
                image_node.image = handle.clone();
            }
            world.entity_mut(content_entity).insert(PendingMusiclistCoverPreview {
                path: path.clone(),
                image: handle,
            });
            world.entity_mut(preview_entity).remove::<PooledCardCover>();

            let fallback_entities = world
                .get::<Children>(preview_entity)
                .map(|children| children.iter().collect::<Vec<_>>())
                .unwrap_or_default();
            for child in fallback_entities {
                if world.get::<PooledCardCoverFallback>(child).is_some() {
                    world.entity_mut(child).insert(Visibility::Hidden);
                }
            }
        });
        Ok(cq)
    })
}

pub(crate) fn on_musiclist_cover_selected(
    ev: On<BrowserSelected>,
    mut commands: Commands,
    contents: Query<(Entity, &MusiclistDetailDialogContent)>,
    previews: Query<(Entity, &MusiclistCoverPreview)>,
) {
    let BrowserSelected::File {
        purpose: PathBrowserPurpose::MusiclistCover { musiclist_id },
        path,
    } = &*ev
    else {
        return;
    };
    for (entity, content) in &contents {
        let DetailDialogData::Local { musiclist, .. } = &content.data else {
            continue;
        };
        if musiclist.id == *musiclist_id {
            commands.entity(entity).insert(PendingMusiclistCoverPath(path.clone()));
            if let Some((preview_entity, _)) = previews
                .iter()
                .find(|(_, preview)| preview.musiclist_id == *musiclist_id)
            {
                commands.trigger(musiclist_cover_preview_task(entity, preview_entity, path.clone()));
            }
        }
    }
}

fn apply_remote_clone_detail_completion(
    world: &mut World,
    button_entity: Entity,
    key: &DetailDialogActionKey,
    i18n: &crate::i18n::I18n,
    complete: bool,
) {
    finish_detail_action(world, button_entity, key);
    world.commands().trigger(remote_clone_notice(i18n, complete));
}

fn finish_unfavorite_musiclist_success(
    world: &mut World,
    guard: MusiclistDetailUnfavoriteGuard,
    key: &DetailDialogActionKey,
) {
    let should_close = world.get_entity(guard.dialog_entity).is_ok();
    finish_detail_action(world, guard.button_entity, key);
    if should_close {
        world.commands().trigger(ui_widget::RequestDialogClose {
            entity: guard.dialog_entity,
        });
    }
}

fn containing_dialog(
    entity: Entity,
    parents: &Query<&ChildOf>,
    dialogs: &Query<(), With<ui_widget::DialogOverlay>>,
) -> Option<Entity> {
    let mut current = entity;
    loop {
        if dialogs.contains(current) {
            return Some(current);
        }
        current = parents.get(current).ok()?.parent();
    }
}

fn save_musiclist_task(
    musiclist: MusicList,
    cover_upload_path: Option<String>,
    guard: MusiclistDetailSaveGuard,
    i18n: crate::i18n::I18n,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let submitted = musiclist.clone();
        let submitted_cover = cover_upload_path.clone();
        let result = ivk
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist,
                cover_upload_path,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| match result {
            Ok(()) => {
                let close_dialog =
                    submitted_draft_is_current(world, guard.button_entity, &submitted, submitted_cover.as_deref());
                finish_save_musiclist_success(world, guard, close_dialog);
            }
            Err(error) => {
                tracing::warn!(error = %error, "Failed to save musiclist detail");
                finish_save_musiclist_failure(world, guard, &i18n);
            }
        });
        Ok(cq)
    })
}

fn sync_favorited_detail_task(
    musiclist_id: String,
    _generation: u64,
    button_entity: Entity,
    i18n: crate::i18n::I18n,
) -> AsyncTask {
    let action_key = DetailDialogActionKey::SyncFavorited {
        musiclist_id: musiclist_id.clone(),
    };
    AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .sync_favorited_musiclist(SyncFavoritedMusiclistInvoke {
                musiclist_id: musiclist_id.clone(),
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            finish_detail_action(world, button_entity, &action_key);
            match result {
                Ok(result) => {
                    world.trigger(crate::ui::widget::catalog_update_dialog::PresentCatalogUpdate(result));
                }
                Err(error) => {
                    tracing::warn!(musiclist_id = %musiclist_id, error = %error, "Failed to sync favorited musiclist");
                    world
                        .commands()
                        .trigger(ShowToast::warning(i18n.t("musiclist-sync-failed")).duration_ms(5000));
                }
            }
        });
        Ok(cq)
    })
}

fn clone_from_favorite_task(musiclist_id: String, button_entity: Entity, i18n: crate::i18n::I18n) -> AsyncTask {
    let action_key = DetailDialogActionKey::CloneFromFavorite {
        musiclist_id: musiclist_id.clone(),
    };
    AsyncTask::spawn(async move |ivk| {
        let result = ivk.clone_from_favorite(CloneFromFavoriteInvoke { musiclist_id }).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            finish_detail_action(world, button_entity, &action_key);
            match result {
                Ok(_) => {
                    world
                        .commands()
                        .trigger(ShowToast::success(i18n.t("musiclist-clone-success")).duration_ms(4000));
                }
                Err(error) => {
                    tracing::warn!(error = %error, "Failed to clone favorited musiclist");
                    world
                        .commands()
                        .trigger(ShowToast::warning(i18n.t("musiclist-clone-failed")).duration_ms(5000));
                }
            }
        });
        Ok(cq)
    })
}

fn unfavorite_musiclist_task(
    musiclist_id: String,
    guard: MusiclistDetailUnfavoriteGuard,
    i18n: crate::i18n::I18n,
) -> AsyncTask {
    let action_key = DetailDialogActionKey::Unfavorite {
        musiclist_id: musiclist_id.clone(),
    };
    AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .unfavorite_musiclist(UnfavoriteMusiclistInvoke { musiclist_id })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| match result {
            Ok(()) => {
                finish_unfavorite_musiclist_success(world, guard, &action_key);
            }
            Err(error) => {
                finish_detail_action(world, guard.button_entity, &action_key);
                tracing::warn!(error = %error, "Failed to unfavorite musiclist");
                world
                    .commands()
                    .trigger(ShowToast::warning(i18n.t("musiclist-unfavorite-failed")).duration_ms(5000));
            }
        });
        Ok(cq)
    })
}

fn remote_musiclist_action_task(
    endpoint_id: String,
    musiclist_id: String,
    favorite: bool,
    button_entity: Entity,
    i18n: crate::i18n::I18n,
) -> AsyncTask {
    let action_key = if favorite {
        DetailDialogActionKey::RemoteFavorite {
            endpoint_id: endpoint_id.clone(),
            musiclist_id: musiclist_id.clone(),
        }
    } else {
        DetailDialogActionKey::RemoteClone {
            endpoint_id: endpoint_id.clone(),
            musiclist_id: musiclist_id.clone(),
        }
    };
    AsyncTask::spawn(async move |ivk| {
        let result = if favorite {
            ivk.favorite_remote_musiclist(FavoriteRemoteMusiclistInvoke {
                endpoint_id,
                musiclist_id,
            })
            .await
            .map(Some)
        } else {
            ivk.clone_remote_musiclist(CloneRemoteMusiclistInvoke {
                endpoint_id,
                musiclist_id,
            })
            .await
            .map(|_| None)
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if favorite {
                finish_detail_action(world, button_entity, &action_key);
                match result {
                    Ok(created) => {
                        if let Some(created) = created {
                            crate::ui::widget::catalog_update_dialog::present_initial_update(
                                world,
                                created.initial_update,
                            );
                        }
                        world
                            .commands()
                            .trigger(ShowToast::success(i18n.t("musiclist-favorite-success")).duration_ms(4000));
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "Failed to run remote musiclist action");
                        world
                            .commands()
                            .trigger(ShowToast::warning(i18n.t("musiclist-favorite-failed")).duration_ms(5000));
                    }
                }
            } else {
                if let Err(error) = &result {
                    tracing::warn!(error = %error, "Failed to run remote musiclist action");
                }
                apply_remote_clone_detail_completion(world, button_entity, &action_key, &i18n, result.is_ok());
            }
        });
        Ok(cq)
    })
}

fn missing_value(i18n: &crate::i18n::I18n, value: &str) -> String {
    if value.trim().is_empty() {
        i18n.t("musiclist-empty-value")
    } else {
        value.to_string()
    }
}

fn short_revision(revision: &str) -> String {
    revision
        .strip_prefix("sha256:")
        .unwrap_or(revision)
        .chars()
        .take(8)
        .collect()
}

fn readonly_field(label: String, value: String) -> impl Bundle {
    readonly_field_content(label, Text::new(value))
}

fn readonly_source_field(label: String, source: crate::ui::source_label::SourceLabel, fallback: String) -> impl Bundle {
    readonly_field_content(label, (source, Text::new(fallback)))
}

fn readonly_field_content(label: String, value: impl Bundle) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(4.0),
            column_gap: Val::Px(4.0),
            ..default()
        },
        children![
            (
                Text::new(label),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
            (
                value,
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ),
        ],
    )
}

pub(crate) fn dialog_field_with_hint(label: String, hint: String, input: impl Bundle) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(6.0),
            column_gap: Val::Px(6.0),
            ..default()
        },
        children![
            (
                Text::new(label),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
            input,
            (
                Text::new(hint),
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
        ],
    )
}

fn cover_field(
    label: String,
    button: Option<(String, String)>,
    cover_hash: String,
    remote_context: Option<RemoteCoverContext>,
    pending_preview: Option<Handle<Image>>,
    icons: crate::plugin::svg_icon::SvgIconsArc,
) -> impl Bundle {
    let preview_musiclist_id = button.as_ref().map(|(_, musiclist_id)| musiclist_id.clone());
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(6.0),
            column_gap: Val::Px(6.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            parent.spawn((
                Text::new(label),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ));
            parent
                .spawn((Node {
                    align_items: AlignItems::Center,
                    row_gap: Val::Px(12.0),
                    column_gap: Val::Px(12.0),
                    ..default()
                },))
                .with_children(|row| {
                    row.spawn((
                        Node {
                            width: Val::Px(64.0),
                            height: Val::Px(64.0),
                            border_radius: BorderRadius::all(Val::Px(12.0)),
                            overflow: Overflow::hidden(),
                            align_items: AlignItems::Center,
                            justify_content: JustifyContent::Center,
                            flex_shrink: 0.0,
                            ..default()
                        },
                        ThemeBackgroundColor(tokens::BG_TERTIARY),
                        Children::spawn(SpawnWith({
                            let icons = icons.clone();
                            let cover_hash = cover_hash.clone();
                            let remote_context = remote_context.clone();
                            let preview_musiclist_id = preview_musiclist_id.clone();
                            let pending_preview = pending_preview.clone();
                            move |cover_spawner: &mut ChildSpawner| {
                                let mut image_node = ImageNode::default();
                                if let Some(handle) = pending_preview.clone() {
                                    image_node.image = handle;
                                }
                                let mut cover_entity = cover_spawner.spawn((
                                    image_node,
                                    Node {
                                        width: Val::Percent(100.0),
                                        height: Val::Percent(100.0),
                                        border: UiRect::all(Val::Px(1.0)),
                                        border_radius: BorderRadius::all(Val::Px(8.0)),
                                        overflow: Overflow::clip(),
                                        justify_content: JustifyContent::Center,
                                        align_items: AlignItems::Center,
                                        ..Default::default()
                                    },
                                    ThemeBorderColor(tokens::BORDER),
                                    children![(
                                        PooledCardCoverFallback,
                                        if pending_preview.is_some() {
                                            Visibility::Hidden
                                        } else {
                                            Visibility::Inherited
                                        },
                                        icons.list(),
                                        Node {
                                            width: Val::Px(24.0),
                                            height: Val::Px(24.0),
                                            ..Default::default()
                                        },
                                        ThemeTextColor(tokens::TEXT_SECONDARY),
                                    )],
                                ));
                                let cover_entity_id = cover_entity.id();
                                cover_entity.insert(PooledCardCover {
                                    cover_hash: cover_hash.clone(),
                                    entity: cover_entity_id,
                                    loaded: cover_hash.is_empty() || pending_preview.is_some(),
                                    remote_context: remote_context.clone(),
                                });
                                if let Some(musiclist_id) = preview_musiclist_id.clone() {
                                    cover_entity.insert(MusiclistCoverPreview { musiclist_id });
                                }
                            }
                        })),
                    ));
                    if let Some((label, musiclist_id)) = button {
                        row.spawn((
                            labelled_button(label, ButtonKind::Secondary, None),
                            DetailCoverSelectButton,
                            cover_select_button_observer(musiclist_id),
                        ));
                    }
                });
        })),
    )
}

fn local_detail_cover_hash(musiclist: &MusicList) -> String {
    musiclist.cover.clone()
}

fn favorited_detail_cover_hash(musiclist: &MusicList) -> String {
    musiclist
        .source_data
        .as_ref()
        .and_then(|source| source.resolved_cover_hash_snapshot.clone())
        .filter(|cover_hash| !cover_hash.is_empty())
        .unwrap_or_else(|| musiclist.cover.clone())
}

fn favorited_detail_remote_context(musiclist: &MusicList) -> Option<RemoteCoverContext> {
    musiclist.source_data.as_ref().map(|source| RemoteCoverContext {
        endpoint_id: source.origin_endpoint_id.clone(),
        remote_library_id: source.origin_id.clone(),
    })
}

fn footer_action_group(children: impl SpawnableList<ChildOf> + Send + Sync + 'static) -> impl Bundle {
    (
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::Center,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            min_width: Val::Px(0.0),
            ..Default::default()
        },
        Children::spawn(children),
    )
}

fn editable_basic_section(
    musiclist: MusicList,
    display_name: String,
    i18n: crate::i18n::I18n,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    can_rename: bool,
    can_edit_public_fields: bool,
    cover_hash: String,
    remote_context: Option<RemoteCoverContext>,
    pending_preview: Option<Handle<Image>>,
) -> impl Bundle {
    let field_name = i18n.t("musiclist-field-name");
    let name_placeholder = i18n.t("musiclist-name-placeholder");
    let field_desc = i18n.t("musiclist-field-description");
    let desc_placeholder = i18n.t("musiclist-description-placeholder");
    let field_note = i18n.t("musiclist-field-note");
    let note_placeholder = i18n.t("musiclist-note-placeholder");
    let note_hint = i18n.t("musiclist-note-private-hint");
    let cover_label = i18n.t("musiclist-cover");
    let select_image_label = i18n.t("musiclist-select-image");

    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            if can_rename {
                parent.spawn(ui_widget::dialog_field(
                    field_name.as_str(),
                    (
                        DetailNameInput,
                        ui_widget::text_input_with_props(ui_widget::TextInputProps {
                            placeholder: name_placeholder,
                            initial_value: musiclist.name.clone(),
                            ..crate::ui::widget::user_text_input::required_name()
                        }),
                    ),
                ));
            } else {
                parent.spawn(readonly_field(field_name, missing_value(&i18n, &display_name)));
            }
            parent.spawn(cover_field(
                cover_label,
                can_edit_public_fields.then(|| (select_image_label, musiclist.id.clone())),
                cover_hash.clone(),
                remote_context.clone(),
                pending_preview.clone(),
                icons.clone(),
            ));
            if can_edit_public_fields {
                let desc_hint = i18n.t(if crate::local_preview(parent.world_mut()) {
                    "musiclist-description-full-edition-hint"
                } else {
                    "musiclist-description-public-hint"
                });
                parent.spawn(dialog_field_with_hint(
                    field_desc,
                    desc_hint,
                    (
                        DetailDescriptionInput,
                        ui_widget::text_input_with_props(ui_widget::TextInputProps {
                            placeholder: desc_placeholder,
                            initial_value: musiclist.description.clone(),
                            min_rows: Some(3),
                            ..crate::ui::widget::user_text_input::description()
                        }),
                    ),
                ));
            } else {
                parent.spawn(readonly_field(field_desc, missing_value(&i18n, &musiclist.description)));
            }
            parent.spawn(dialog_field_with_hint(
                field_note,
                note_hint,
                (
                    DetailNoteInput,
                    ui_widget::text_input_with_props(ui_widget::TextInputProps {
                        placeholder: note_placeholder,
                        initial_value: musiclist.note,
                        min_rows: Some(3),
                        ..crate::ui::widget::user_text_input::note()
                    }),
                ),
            ));
        })),
    )
}

fn sharing_section(musiclist: MusicList, allow_share: bool, i18n: crate::i18n::I18n) -> impl Bundle {
    let share_label = i18n.t("musiclist-share");
    let export_label = i18n.t("musiclist-export");
    let export_hint = i18n.t("musiclist-export-hint");
    let musiclist_id = musiclist.id.clone();
    (
        bevy_flair::prelude::ClassList::new("ordinary-compact-preferences"),
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            if allow_share {
                parent.spawn(crate::ui::widget::setting_row::settings_row_with_initial_switch(
                    share_label,
                    String::new(),
                    musiclist.shared,
                    (
                        MlShareSwitch(musiclist.id.clone()),
                        bevy::ui_widgets::observe(bevy::ui_widgets::checkbox_self_update),
                    ),
                ));
            }
            parent.spawn((
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(8.0),
                    column_gap: Val::Px(8.0),
                    padding: UiRect::top(Val::Px(8.0)),
                    ..default()
                },
                children![
                    (
                        Text::new(export_hint),
                        TextFont {
                            font_size: bevy::text::FontSize::Px(12.0),
                            ..default()
                        },
                        ThemeTextColor(tokens::TEXT_TERTIARY),
                    ),
                    (
                        ExportMusiclistButton,
                        labelled_button(export_label, ButtonKind::Secondary, None),
                        export_button_observer(musiclist_id, i18n.clone(), cfg!(target_os = "android")),
                    ),
                ],
            ));
        })),
    )
}

fn content_sync_text_for_meta(i18n: &crate::i18n::I18n, meta: &FavoritedSyncMetaDto) -> String {
    match favorite_content_sync_projection(&meta.content_sync_state, meta.last_track_resolution.as_ref()) {
        FavoriteContentSyncProjection::Status { message_key } => i18n.t(message_key),
        FavoriteContentSyncProjection::Partial {
            message_key,
            resolved_count,
            total_count,
        } => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("resolved", resolved_count as i64);
            args.set("total", total_count as i64);
            i18n.t_args(message_key, &args)
        }
    }
}

fn favorite_refresh_value_key(meta: &FavoritedSyncMetaDto) -> &'static str {
    if meta.source_state == FavoriteSourceState::SourceDeleted {
        return "musiclist-detail-refresh-unavailable";
    }
    if meta.access_state != FavoriteAccessState::Allowed
        || meta.source_state == FavoriteSourceState::NotShared
        || matches!(
            meta.content_sync_state,
            ContentSyncState::Dirty | ContentSyncState::SyncFailed
        )
        || meta.availability_state == AvailabilityState::SourceOffline
        || meta.subscription_state == SubscriptionState::PendingSubscribe
        || matches!(
            meta.last_sync_error.as_ref(),
            Some(
                SyncErrorKind::AccessRevoked
                    | SyncErrorKind::PermissionDenied
                    | SyncErrorKind::SubscribeFailed
                    | SyncErrorKind::TransportFailed { .. }
                    | SyncErrorKind::SnapshotFailed
                    | SyncErrorKind::SourceOffline
                    | SyncErrorKind::Unknown
            )
        )
        || meta
            .last_track_resolution
            .as_ref()
            .is_some_and(|summary| !track_resolution_is_complete(summary))
    {
        return "musiclist-detail-refresh-available";
    }

    if meta.content_sync_state == ContentSyncState::Synced {
        return "musiclist-detail-refresh-current";
    }

    "musiclist-detail-refresh-available"
}

fn favorite_section(musiclist: MusicList, i18n: crate::i18n::I18n) -> impl Bundle {
    let source = musiclist.source_data.clone().unwrap_or_default();
    let meta = FavoritedSyncMetaDto::from_source(&source).unwrap_or_default();
    let source_label = i18n.t("musiclist-detail-source");
    let sync_label = i18n.t("musiclist-detail-sync");
    let refresh_label = i18n.t("musiclist-detail-refresh");
    let refresh_value = i18n.t(favorite_refresh_value_key(&meta));
    let update_label = i18n.t("musiclist-sync");
    let clone_label = i18n.t("musiclist-clone");
    let unfavorite_label = i18n.t("musiclist-unfavorite");
    let sync_id = musiclist.id.clone();
    let clone_id = musiclist.id.clone();
    let unfavorite_id = musiclist.id.clone();
    (
        bevy_flair::prelude::ClassList::new("ordinary-compact-preferences"),
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            parent.spawn(readonly_source_field(
                source_label,
                crate::ui::source_label::SourceLabel::source(&source),
                missing_value(&i18n, &source.origin_display_name),
            ));
            parent.spawn(readonly_field(sync_label, content_sync_text_for_meta(&i18n, &meta)));
            parent.spawn(readonly_field(refresh_label, refresh_value));
            let target = lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Musiclist(musiclist.id.clone());
            parent.spawn(crate::ui::widget::catalog_update_dialog::target_status(
                target.clone(),
                Some(source.clone()),
                &i18n,
            ));
            parent.spawn(
                crate::ui::widget::catalog_update_dialog::subscription_auto_update_control(
                    lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Musiclist(musiclist.id.clone()),
                    &i18n,
                ),
            );
            parent.spawn(footer_action_group((
                SpawnWith({
                    let i18n = i18n.clone();
                    move |parent: &mut ChildSpawner| {
                        let mut button = parent.spawn((
                            labelled_button(update_label, ButtonKind::Secondary, None),
                            bevy::ui_widgets::observe({
                                let i18n = i18n.clone();
                                move |ev: On<Activate>,
                                      mut commands: Commands,
                                      mut action_state: ResMut<MusiclistDetailActionState>,
                                      dialog_state: Res<MusiclistDetailDialogState>| {
                                    let action_key = DetailDialogActionKey::SyncFavorited {
                                        musiclist_id: sync_id.clone(),
                                    };
                                    if !try_begin_detail_action(&mut action_state, action_key) {
                                        return;
                                    }
                                    commands.entity(ev.entity).insert(InteractionDisabled);
                                    commands.trigger(sync_favorited_detail_task(
                                        sync_id.clone(),
                                        dialog_state.generation,
                                        ev.entity,
                                        i18n.clone(),
                                    ));
                                }
                            }),
                        ));
                        if meta.source_state == FavoriteSourceState::SourceDeleted {
                            button.insert(InteractionDisabled);
                        }
                    }
                }),
                Spawn((
                    labelled_button(clone_label, ButtonKind::Secondary, None),
                    bevy::ui_widgets::observe({
                        let i18n = i18n.clone();
                        move |ev: On<Activate>,
                              mut commands: Commands,
                              mut action_state: ResMut<MusiclistDetailActionState>| {
                            let action_key = DetailDialogActionKey::CloneFromFavorite {
                                musiclist_id: clone_id.clone(),
                            };
                            if !try_begin_detail_action(&mut action_state, action_key) {
                                return;
                            }
                            commands.entity(ev.entity).insert(InteractionDisabled);
                            commands.trigger(clone_from_favorite_task(clone_id.clone(), ev.entity, i18n.clone()));
                        }
                    }),
                )),
                Spawn((
                    labelled_button(unfavorite_label, ButtonKind::Destructive, None),
                    bevy::ui_widgets::observe({
                        let i18n = i18n.clone();
                        move |ev: On<Activate>,
                              mut commands: Commands,
                              mut action_state: ResMut<MusiclistDetailActionState>,
                              parents: Query<&ChildOf>,
                              dialogs: Query<(), With<ui_widget::DialogOverlay>>| {
                            let Some(dialog_entity) = containing_dialog(ev.entity, &parents, &dialogs) else {
                                return;
                            };
                            let action_key = DetailDialogActionKey::Unfavorite {
                                musiclist_id: unfavorite_id.clone(),
                            };
                            if !try_begin_detail_action(&mut action_state, action_key) {
                                return;
                            }
                            commands.entity(ev.entity).insert(InteractionDisabled);
                            commands.trigger(unfavorite_musiclist_task(
                                unfavorite_id.clone(),
                                MusiclistDetailUnfavoriteGuard {
                                    dialog_entity,
                                    button_entity: ev.entity,
                                },
                                i18n.clone(),
                            ));
                        }
                    }),
                )),
            )));
        })),
    )
}

fn remote_basic_section(
    endpoint_id: String,
    display_name: String,
    remote_musiclist_id: String,
    revision_id: String,
    musiclist: MusicList,
    resolved_cover_hash: String,
    i18n: crate::i18n::I18n,
    icons: crate::plugin::svg_icon::SvgIconsArc,
) -> impl Bundle {
    let resolved_cover_hash = if resolved_cover_hash.is_empty() {
        musiclist.cover.clone()
    } else {
        resolved_cover_hash
    };
    let name =
        crate::ui::display_name::musiclist_display_name(&i18n, &musiclist, Some((&endpoint_id, &remote_musiclist_id)));
    let source_label = i18n.t("musiclist-detail-source");
    let revision_label = i18n.t("musiclist-detail-revision");
    let source_name = crate::ui::source_label::SourceLabel::new(&endpoint_id, &display_name);
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            ..default()
        },
        children![
            readonly_field(i18n.t("musiclist-field-name"), missing_value(&i18n, &name)),
            cover_field(
                i18n.t("musiclist-cover"),
                None,
                resolved_cover_hash,
                Some(RemoteCoverContext {
                    endpoint_id,
                    remote_library_id: remote_musiclist_id,
                }),
                None,
                icons,
            ),
            readonly_field(
                i18n.t("musiclist-field-description"),
                missing_value(&i18n, &musiclist.description)
            ),
            readonly_source_field(source_label, source_name, display_name),
            readonly_field(revision_label, missing_value(&i18n, &short_revision(&revision_id))),
        ],
    )
}

fn spawn_tab_bar(body: &mut ChildSpawner, labels: &[String]) -> Entity {
    let label_refs: Vec<&str> = labels.iter().map(|label| label.as_str()).collect();
    body.spawn((MusiclistDetailDialogTabBar, ui_widget::tab_bar(&label_refs, 0)))
        .id()
}

fn spawn_dialog_section(body: &mut ChildSpawner, _section: DetailSection, bundle: impl Bundle) {
    body.spawn((MusiclistDetailDialogSection, bundle));
}

fn show_detail_section(
    world: &mut World,
    content: Entity,
    focus: Entity,
    data: DetailDialogData,
    section: DetailSection,
    i18n: crate::i18n::I18n,
    icons: crate::plugin::svg_icon::SvgIconsArc,
) {
    let (pane, created) = crate::ui::widget::section_tabs::show_retained_section(world, content, section, focus);
    if created {
        let preview = world.get::<PendingMusiclistCoverPath>(content).and_then(|path| {
            world
                .get::<PendingMusiclistCoverPreview>(content)
                .filter(|preview| preview.path == path.0)
                .map(|preview| preview.image.clone())
        });
        world
            .entity_mut(pane)
            .with_children(|body| spawn_selected_dialog_section(body, data, section, i18n, icons, preview));
    }
}

fn spawn_selected_dialog_section(
    body: &mut ChildSpawner,
    data: DetailDialogData,
    section: DetailSection,
    i18n: crate::i18n::I18n,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    pending_preview: Option<Handle<Image>>,
) {
    match (data, section) {
        (
            DetailDialogData::Local {
                musiclist,
                can_rename,
                name_owner,
                ..
            },
            DetailSection::Basic,
        ) => spawn_dialog_section(
            body,
            DetailSection::Basic,
            editable_basic_section(
                musiclist.clone(),
                crate::ui::display_name::musiclist_display_name(
                    &i18n,
                    &musiclist,
                    name_owner.as_deref().map(|owner| (owner, musiclist.id.as_str())),
                ),
                i18n,
                icons,
                can_rename,
                true,
                local_detail_cover_hash(&musiclist),
                None,
                pending_preview,
            ),
        ),
        (DetailDialogData::Local { musiclist, .. }, DetailSection::Sharing) => {
            let allow_share = !crate::local_preview(body.world_mut()) && musiclist.can_be_shared();
            spawn_dialog_section(
                body,
                DetailSection::Sharing,
                sharing_section(musiclist, allow_share, i18n),
            );
        }
        (DetailDialogData::Favorited { musiclist }, DetailSection::Basic) => spawn_dialog_section(
            body,
            DetailSection::Basic,
            editable_basic_section(
                musiclist.clone(),
                crate::ui::display_name::musiclist_display_name(&i18n, &musiclist, None),
                i18n,
                icons,
                false,
                false,
                favorited_detail_cover_hash(&musiclist),
                favorited_detail_remote_context(&musiclist),
                None,
            ),
        ),
        (DetailDialogData::Favorited { musiclist }, DetailSection::Favorite) => {
            spawn_dialog_section(body, DetailSection::Favorite, favorite_section(musiclist, i18n));
        }
        (DetailDialogData::Favorited { musiclist }, DetailSection::Sharing) => {
            spawn_dialog_section(body, DetailSection::Sharing, sharing_section(musiclist, false, i18n));
        }
        (
            DetailDialogData::Remote {
                endpoint_id,
                display_name,
                remote_musiclist_id,
                musiclist,
                revision_id,
                resolved_cover_hash,
            },
            DetailSection::Basic,
        ) => spawn_dialog_section(
            body,
            DetailSection::Basic,
            remote_basic_section(
                endpoint_id,
                display_name,
                remote_musiclist_id,
                revision_id,
                musiclist,
                resolved_cover_hash,
                i18n,
                icons,
            ),
        ),
        _ => {}
    }
}

#[derive(Resource, Default)]
pub(crate) struct FavoritedDetailReadState(u64);

/// Source state changes are reread after the committed notification, rather
/// than treating a start-operation reply as a completed metadata update.
pub(crate) fn on_favorited_detail_changed(
    event: On<crate::ui::ui_event::FavoritedContentChanged>,
    contents: Query<&MusiclistDetailDialogContent>,
    state: Res<MusiclistDetailDialogState>,
    mut reads: ResMut<FavoritedDetailReadState>,
    mut commands: Commands,
) {
    let Some(id) = event.0.local_musiclist_id.as_ref() else {
        return;
    };
    if !contents
        .iter()
        .any(|content| matches!(&content.data, DetailDialogData::Favorited { musiclist } if &musiclist.id == id))
    {
        return;
    }
    let id = id.clone();
    let generation = state.generation;
    reads.0 = reads.0.wrapping_add(1);
    let read_generation = reads.0;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.get_musiclist(GetMusiclistInvoke { id: id.clone() }).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world
                .get_resource::<FavoritedDetailReadState>()
                .is_none_or(|reads| reads.0 != read_generation)
            {
                return;
            }
            match result {
                Ok(detail) => {
                    apply_favorited_detail_refresh_if_current(world, &id, generation, detail.music_list);
                }
                Err(error) => tracing::debug!(error = %error, "favorite detail status could not refresh"),
            }
        });
        Ok(cq)
    }));
}

fn apply_favorited_detail_refresh_if_current(
    world: &mut World,
    musiclist_id: &str,
    generation: u64,
    refreshed_musiclist: MusicList,
) -> bool {
    let target = current_favorited_detail_target(world, musiclist_id, generation);
    let Some((content_entity, tab_bar_entity)) = target else {
        return false;
    };
    let favorite_tab_is_active = world
        .get::<ui_widget::TabBar>(tab_bar_entity)
        .is_some_and(|tab_bar| tab_bar.active_index == 2);
    let refreshed_data = DetailDialogData::Favorited {
        musiclist: refreshed_musiclist,
    };
    let Some(mut content) = world.get_mut::<MusiclistDetailDialogContent>(content_entity) else {
        return false;
    };
    let changed = match &content.data {
        DetailDialogData::Favorited { musiclist } => match &refreshed_data {
            DetailDialogData::Favorited { musiclist: refreshed } => musiclist != refreshed,
            _ => true,
        },
        _ => true,
    };
    content.data = refreshed_data.clone();
    if !changed {
        return true;
    }
    for section in [DetailSection::Sharing, DetailSection::Favorite] {
        if let Some(pane) = crate::ui::widget::section_tabs::find_retained_section(world, content_entity, &section) {
            let focus = crate::ui::widget::section_tabs::indexed_tab_focus(
                world,
                tab_bar_entity,
                if section == DetailSection::Sharing { 1 } else { 2 },
            );
            ui_widget::focus::leave_subtree(world, pane, focus);
            world.despawn(pane);
        }
    }

    if favorite_tab_is_active {
        let Some(i18n) = world.get_resource::<crate::i18n::I18n>().cloned() else {
            return true;
        };
        let Some(icons) = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.clone()) else {
            return true;
        };
        let focus = crate::ui::widget::section_tabs::indexed_tab_focus(world, tab_bar_entity, 2);
        show_detail_section(
            world,
            content_entity,
            focus,
            refreshed_data,
            DetailSection::Favorite,
            i18n,
            icons,
        );
        world.flush();
    }

    true
}

fn current_favorited_detail_target(world: &mut World, musiclist_id: &str, generation: u64) -> Option<(Entity, Entity)> {
    if !is_current_generation(world, generation) {
        return None;
    }

    let mut contents = world.query::<(Entity, &MusiclistDetailDialogContent)>();
    contents.iter(world).find_map(|(entity, content)| match &content.data {
        DetailDialogData::Favorited { musiclist } if musiclist.id == musiclist_id => Some((entity, content.tab_bar)),
        _ => None,
    })
}

fn spawn_detail_dialog(world: &mut World, data: DetailDialogData) {
    show_detail_dialog(world, data, None);
}

fn show_detail_dialog(world: &mut World, data: DetailDialogData, existing: Option<Entity>) {
    if existing.is_none()
        && world
            .query_filtered::<(), With<ui_widget::DialogOverlay>>()
            .iter(world)
            .next()
            .is_some()
    {
        return;
    }
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let title = i18n.t("musiclist-detail");
    let basic_label = i18n.t("musiclist-detail-basic");
    let sharing_label = i18n.t(if crate::local_preview(world) {
        "musiclist-export"
    } else {
        "musiclist-detail-sharing"
    });
    let favorite_label = i18n.t("musiclist-detail-favorite");
    let close_label = i18n.t("close");
    let save_label = i18n.t("save");
    let clone_label = i18n.t("musiclist-clone");
    let favorite_action_label = i18n.t("musiclist-favorite");
    let save_note_label = i18n.t("musiclist-save-note");
    let local_data = data.clone();
    let body_i18n = i18n.clone();
    let footer_i18n = i18n.clone();
    let close_icon = icons.x();
    let body = SpawnWith(move |body: &mut ChildSpawner| match local_data.clone() {
        DetailDialogData::Local {
            musiclist,
            can_rename,
            can_delete,
            name_owner,
        } => {
            let tab_bar = spawn_tab_bar(body, &[basic_label.clone(), sharing_label.clone()]);
            let data = DetailDialogData::Local {
                musiclist,
                can_rename,
                can_delete,
                name_owner,
            };
            body.spawn((
                MusiclistDetailDialogContent {
                    tab_bar,
                    data: data.clone(),
                },
                Node {
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
                Children::spawn(SpawnWith(move |content: &mut ChildSpawner| {
                    let viewport = content.target_entity();
                    show_detail_section(
                        content.world_mut(),
                        viewport,
                        tab_bar,
                        data,
                        DetailSection::Basic,
                        body_i18n.clone(),
                        icons.clone(),
                    );
                })),
            ));
        }
        DetailDialogData::Favorited { musiclist } => {
            let tab_bar = spawn_tab_bar(
                body,
                &[basic_label.clone(), sharing_label.clone(), favorite_label.clone()],
            );
            let data = DetailDialogData::Favorited { musiclist };
            body.spawn((
                MusiclistDetailDialogContent {
                    tab_bar,
                    data: data.clone(),
                },
                Node {
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
                Children::spawn(SpawnWith(move |content: &mut ChildSpawner| {
                    let viewport = content.target_entity();
                    show_detail_section(
                        content.world_mut(),
                        viewport,
                        tab_bar,
                        data,
                        DetailSection::Basic,
                        body_i18n.clone(),
                        icons.clone(),
                    );
                })),
            ));
        }
        DetailDialogData::Remote {
            endpoint_id,
            display_name,
            remote_musiclist_id,
            musiclist,
            revision_id,
            resolved_cover_hash,
        } => {
            let tab_bar = spawn_tab_bar(body, std::slice::from_ref(&basic_label));
            let data = DetailDialogData::Remote {
                endpoint_id,
                display_name,
                remote_musiclist_id,
                musiclist,
                revision_id,
                resolved_cover_hash,
            };
            body.spawn((
                MusiclistDetailDialogContent {
                    tab_bar,
                    data: data.clone(),
                },
                Node {
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
                Children::spawn(SpawnWith(move |content: &mut ChildSpawner| {
                    let viewport = content.target_entity();
                    show_detail_section(
                        content.world_mut(),
                        viewport,
                        tab_bar,
                        data,
                        DetailSection::Basic,
                        body_i18n.clone(),
                        icons.clone(),
                    );
                })),
            ));
        }
    });
    let footer = SpawnWith(move |footer: &mut ChildSpawner| match data.clone() {
        DetailDialogData::Local {
            musiclist, can_delete, ..
        } => {
            if can_delete
                && musiclist.source_type != lianyin_share::structs::music_list::SourceType::RemoteMusiclistSnapshot
            {
                let delete_id = musiclist.id.clone();
                let delete_name = musiclist.name.clone();
                footer.spawn(
                        (ui_widget::design_system::labelled_button((footer_i18n.t("delete")).into(), ui_widget::design_system::ButtonKind::Destructive, None), bevy::ui_widgets::observe(
                                move |ev: On<Activate>,
                                      mut commands: Commands,
                                      save_state: Res<MusiclistDetailSaveState>,
                                      parents: Query<&ChildOf>,
                                      mut overlays: Query<&mut Visibility, With<ui_widget::DialogOverlay>>| {
                                    if save_state.in_flight.contains_key(&delete_id) {
                                        return;
                                    }
                                    let Some(dialog) = parents.iter_ancestors(ev.entity).find(|entity| overlays.contains(*entity)) else {
                                        return;
                                    };
                                    commands.entity(ev.entity).insert(InteractionDisabled);
                                    if let Ok(mut visibility) = overlays.get_mut(dialog) {
                                        *visibility = Visibility::Hidden;
                                    }
                                    let musiclist_id = delete_id.clone();
                                    let musiclist_name = delete_name.clone();
                                    commands.trigger(crate::plugin::DeferredTask::next(move |commands| {
                                        commands.trigger(ui_widget::RequestDialogClose { entity: dialog });
                                        commands.trigger(super::musiclist::OpenDeleteMusiclistDialog {
                                            musiclist_id,
                                            musiclist_name,
                                        });
                                    }));
                                },
                            )),
                    );
                footer.spawn(Node {
                    flex_grow: 1.0,
                    ..default()
                });
            }
            footer.spawn(footer_action_group((
                Spawn((
                    ui_widget::design_system::labelled_button(
                        (close_label.clone()).into(),
                        ui_widget::design_system::ButtonKind::Secondary,
                        None,
                    ),
                    bevy::ui_widgets::observe(|ev: On<Activate>, mut commands: Commands| {
                        commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                    }),
                )),
                Spawn((
                    ui_widget::design_system::labelled_button(
                        (save_label.clone()).into(),
                        ui_widget::design_system::ButtonKind::Primary,
                        None,
                    ),
                    detail_save_button_observer(footer_i18n.clone()),
                )),
            )));
        }
        DetailDialogData::Favorited { .. } => {
            footer.spawn(footer_action_group((
                Spawn((
                    ui_widget::design_system::labelled_button(
                        (close_label.clone()).into(),
                        ui_widget::design_system::ButtonKind::Secondary,
                        None,
                    ),
                    bevy::ui_widgets::observe(|ev: On<Activate>, mut commands: Commands| {
                        commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                    }),
                )),
                Spawn((
                    ui_widget::design_system::labelled_button(
                        (save_note_label.clone()).into(),
                        ui_widget::design_system::ButtonKind::Primary,
                        None,
                    ),
                    detail_save_button_observer(footer_i18n.clone()),
                )),
            )));
        }
        DetailDialogData::Remote {
            endpoint_id,
            remote_musiclist_id,
            ..
        } => {
            let favorite_endpoint = endpoint_id.clone();
            let favorite_id = remote_musiclist_id.clone();
            let clone_endpoint = endpoint_id.clone();
            let clone_id = remote_musiclist_id.clone();
            footer.spawn(footer_action_group((
                Spawn((
                    ui_widget::design_system::labelled_button(
                        (favorite_action_label.clone()).into(),
                        ui_widget::design_system::ButtonKind::Secondary,
                        None,
                    ),
                    bevy::ui_widgets::observe({
                        let i18n = footer_i18n.clone();
                        move |ev: On<Activate>,
                              mut commands: Commands,
                              mut action_state: ResMut<MusiclistDetailActionState>| {
                            let action_key = DetailDialogActionKey::RemoteFavorite {
                                endpoint_id: favorite_endpoint.clone(),
                                musiclist_id: favorite_id.clone(),
                            };
                            if !try_begin_detail_action(&mut action_state, action_key) {
                                return;
                            }
                            commands.entity(ev.entity).insert(InteractionDisabled);
                            commands.trigger(remote_musiclist_action_task(
                                favorite_endpoint.clone(),
                                favorite_id.clone(),
                                true,
                                ev.entity,
                                i18n.clone(),
                            ));
                        }
                    }),
                )),
                Spawn((
                    ui_widget::design_system::labelled_button(
                        (clone_label.clone()).into(),
                        ui_widget::design_system::ButtonKind::Secondary,
                        None,
                    ),
                    bevy::ui_widgets::observe({
                        let i18n = footer_i18n.clone();
                        move |ev: On<Activate>,
                              mut commands: Commands,
                              mut action_state: ResMut<MusiclistDetailActionState>| {
                            let action_key = DetailDialogActionKey::RemoteClone {
                                endpoint_id: clone_endpoint.clone(),
                                musiclist_id: clone_id.clone(),
                            };
                            if !try_begin_detail_action(&mut action_state, action_key) {
                                return;
                            }
                            commands.entity(ev.entity).insert(InteractionDisabled);
                            commands.trigger(remote_musiclist_action_task(
                                clone_endpoint.clone(),
                                clone_id.clone(),
                                false,
                                ev.entity,
                                i18n.clone(),
                            ));
                        }
                    }),
                )),
            )));
            footer.spawn((Node {
                flex_grow: 1.0,
                ..Default::default()
            },));
            footer.spawn(footer_action_group(Spawn((
                ui_widget::design_system::labelled_button(
                    (close_label.clone()).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                bevy::ui_widgets::observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ))));
        }
    });
    if let Some(root) = existing {
        let descendants = crate::ui::catalog_refresh::descendants(world, root);
        let body_entity = descendants
            .iter()
            .copied()
            .find(|&entity| world.get::<ui_widget::controls::dialog::DialogBody>(entity).is_some());
        let footer_entity = descendants
            .iter()
            .copied()
            .find(|&entity| world.get::<ui_widget::controls::dialog::DialogFooter>(entity).is_some());
        if let (Some(body_entity), Some(footer_entity)) = (body_entity, footer_entity) {
            world
                .entity_mut(body_entity)
                .despawn_children()
                .insert(Children::spawn(body));
            world
                .entity_mut(footer_entity)
                .despawn_children()
                .insert(Children::spawn(footer));
        }
    } else {
        let Some(popup_layer) = world.query_filtered::<Entity, With<PopupLayer>>().iter(world).next() else {
            warn!("PopupLayer not found");
            return;
        };
        ui_widget::spawn_task_dialog_with_footer(
            &mut world.commands(),
            popup_layer,
            title.as_str(),
            680.0,
            720.0,
            close_icon,
            body,
            footer,
        );
    }
}

pub(crate) fn on_musiclist_detail_tab_changed(ev: On<ui_widget::TabChanged>, mut commands: Commands) {
    let (tab_bar, index) = (ev.tab_bar_entity, ev.index);
    commands.queue(move |world: &mut World| {
        if world.get::<MusiclistDetailDialogTabBar>(tab_bar).is_none() {
            return;
        }
        let targets: Vec<Entity> = world
            .query::<(Entity, &MusiclistDetailDialogContent)>()
            .iter(world)
            .filter_map(|(entity, content)| (content.tab_bar == tab_bar).then_some(entity))
            .collect();
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        for content in targets {
            let Some(data) = read_detail_draft(world, content) else {
                continue;
            };
            let section = match (&data, index) {
                (_, 0) => DetailSection::Basic,
                (DetailDialogData::Local { .. } | DetailDialogData::Favorited { .. }, 1) => DetailSection::Sharing,
                (DetailDialogData::Favorited { .. }, 2) => DetailSection::Favorite,
                _ => continue,
            };
            if let Some(parent) = world.get::<ChildOf>(content).map(ChildOf::parent) {
                crate::ui::catalog_refresh::reset_scroll_viewport(world, parent);
            }
            let focus = crate::ui::widget::section_tabs::indexed_tab_focus(world, tab_bar, index);
            show_detail_section(world, content, focus, data, section, i18n.clone(), icons.clone());
        }
    });
}

pub(crate) fn on_open_musiclist_detail_dialog(
    ev: On<OpenMusiclistDetailDialog>,
    mut commands: Commands,
    mut state: ResMut<MusiclistDetailDialogState>,
) {
    state.generation = state.generation.saturating_add(1);
    let generation = state.generation;
    let target = ev.target.clone();
    commands.queue(move |world: &mut World| loading::open(world, target, generation));
}

#[cfg(test)]
mod tests {
    use bevy::{
        asset::AssetPlugin,
        prelude::*,
        ui::{InteractionDisabled, ScrollPosition},
        ui_widgets::Activate,
    };
    use bevy_resvg::prelude::SvgPlugin;
    use lianyin_share::structs::{
        filesystem::BrowserSelectionMode,
        invoke::{
            ExportMusiclistM3u8ErrorKind, ExportMusiclistM3u8Result, ExportMusiclistM3u8Return, GetMusiclistReturn,
            GetRemoteMusiclistDetailReturn, Ivk,
        },
        music_list::{ListKind, MusicList},
        sharing::{
            ContentSource, ContentSyncState, FavoriteAccessState, FavoriteSourceState, FavoritedSyncMetaDto,
            SharedContentMode, TrackResolutionSummary,
        },
    };
    use ui_widget::controls::toast::{ShowToast, ToastLevel};

    use super::{
        DetailCoverSelectButton, DetailDescriptionInput, DetailDialogActionKey, DetailDialogData, DetailNameInput,
        DetailNoteInput, ExportClickAction, ExportMusiclistButton, LoadedRemoteMusiclistDetail, MusiclistCoverPreview,
        MusiclistDetailActionState, MusiclistDetailDialogContent, MusiclistDetailDialogSection,
        MusiclistDetailDialogState, MusiclistDetailDialogTabBar, MusiclistDetailDialogTarget, MusiclistDetailSaveGuard,
        MusiclistDetailSaveInFlight, MusiclistDetailSaveState, MusiclistDetailUnfavoriteGuard,
        OpenMusiclistDetailDialog, PendingMusiclistCoverPath, apply_edit_inputs, apply_export_completion,
        apply_favorited_detail_refresh_if_current, apply_note_input, clone_from_favorite_task,
        cover_select_button_observer, export_button_observer, export_click_action, favorite_refresh_value_key,
        finish_detail_action, finish_save_musiclist_failure, finish_save_musiclist_success,
        finish_unfavorite_musiclist_success, load_musiclist_cover_preview, on_musiclist_detail_tab_changed,
        on_open_musiclist_detail_dialog, save_musiclist_task, short_revision, spawn_detail_dialog,
        sync_favorited_detail_task, try_begin_detail_action, try_begin_save_musiclist,
    };
    use crate::{
        i18n::build_i18n,
        invoke_sender::InvokeSender,
        plugin::{
            AsyncTask,
            svg_icon::{Icons, ResSvgIcons},
        },
        ui::{
            popup::PopupLayer,
            view::musiclists::MlShareSwitch,
            widget::folder_browser::{BrowserSelected, OpenPathBrowser, PathBrowserPurpose},
            widget::pooled_card_grid::{PooledCardCover, RemoteCoverContext},
        },
    };

    #[derive(Resource, Default)]
    struct ToastMessages(Vec<String>);

    #[derive(Resource, Default, Debug, PartialEq, Eq)]
    struct CloneNotices(Vec<(ToastLevel, String, u64)>);

    #[derive(Resource, Default)]
    struct CloseDialogCount(usize);

    #[derive(Resource, Default)]
    struct CapturedAsyncTasks(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct WarningCount(u32);

    #[derive(Resource, Default, Debug, PartialEq, Eq)]
    struct BrowserRequests(Vec<(PathBrowserPurpose, BrowserSelectionMode, Option<Vec<String>>)>);

    fn capture_async_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedAsyncTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    fn capture_browser_request(event: On<OpenPathBrowser>, mut requests: ResMut<BrowserRequests>) {
        requests.0.push((
            event.purpose.clone(),
            event.mode.clone(),
            event.filter.as_ref().map(|filter| filter.allowed_extensions.clone()),
        ));
    }

    fn collect_descendants(world: &World, root: Entity, out: &mut Vec<Entity>) {
        let Some(children) = world.get::<Children>(root) else {
            return;
        };
        for child in children.iter() {
            out.push(child);
            collect_descendants(world, child, out);
        }
    }

    fn button_with_label(app: &mut App, label: &str) -> Entity {
        let label_entity = app
            .world_mut()
            .query::<(Entity, &Text)>()
            .iter(app.world())
            .filter_map(|(entity, text)| (text.0 == label).then_some(entity))
            .next()
            .unwrap_or_else(|| panic!("button label {label:?} should exist"));
        app.world()
            .get::<ChildOf>(label_entity)
            .unwrap_or_else(|| panic!("button label {label:?} should have a parent"))
            .parent()
    }

    #[test]
    fn user_text_musiclist_submit_detail_observer_rejects_invalid_input_without_save_guard() {
        let mut app = dialog_test_app();
        app.init_resource::<MusiclistDetailSaveState>()
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<WarningCount>()
            .add_observer(capture_async_task)
            .add_observer(|_: On<ShowToast>, mut count: ResMut<WarningCount>| count.0 += 1);
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Original name"));
        app.update();
        let input = app
            .world_mut()
            .query_filtered::<Entity, With<DetailNameInput>>()
            .single(app.world())
            .expect("detail name input");
        app.world_mut()
            .entity_mut(input)
            .get_mut::<ui_widget::TextInputValue>()
            .expect("detail name value")
            .0 = "invalid\nname".to_string();
        let footer = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::DialogFooter>>()
            .single(app.world())
            .expect("dialog footer");
        let mut descendants_list = Vec::new();
        collect_descendants(app.world(), footer, &mut descendants_list);
        let save = descendants_list
            .into_iter()
            .find(|entity| {
                app.world()
                    .get::<bevy_flair::prelude::ClassList>(*entity)
                    .is_some_and(|classes| {
                        classes.contains("button") && !classes.contains("soft") && !classes.contains("ghost")
                    })
            })
            .expect("save button");

        app.world_mut().trigger(Activate { entity: save });
        app.update();
        app.update();

        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
        assert!(app.world().resource::<MusiclistDetailSaveState>().in_flight.is_empty());
        assert_eq!(app.world().resource::<WarningCount>().0, 1);
        assert!(!app.world().entity(save).contains::<InteractionDisabled>());
    }

    fn favorite_meta_with(
        access_state: FavoriteAccessState,
        source_state: FavoriteSourceState,
        content_sync_state: ContentSyncState,
    ) -> FavoritedSyncMetaDto {
        FavoritedSyncMetaDto {
            access_state,
            source_state,
            content_sync_state,
            ..FavoritedSyncMetaDto::default()
        }
    }

    fn favorited_musiclist(
        id: &str,
        content_sync_state: ContentSyncState,
        last_track_resolution: Option<TrackResolutionSummary>,
    ) -> MusicList {
        MusicList {
            id: id.to_string(),
            name: format!("Favorite {id}"),
            source_data: Some(ContentSource {
                mode: SharedContentMode::Favorited,
                content_sync_state,
                last_track_resolution,
                ..ContentSource::default()
            }),
            ..MusicList::default()
        }
    }

    fn detail_refresh_world(generation: u64, musiclist: Option<MusicList>) -> (World, Option<Entity>) {
        let mut world = World::default();
        world.insert_resource(MusiclistDetailDialogState { generation });
        let content = musiclist.map(|musiclist| {
            let tab_bar = world.spawn(ui_widget::TabBar { active_index: 0 }).id();
            world
                .spawn(MusiclistDetailDialogContent {
                    tab_bar,
                    data: DetailDialogData::Favorited { musiclist },
                })
                .id()
        });
        (world, content)
    }

    #[test]
    fn matching_favorited_detail_refresh_applies_new_sync_state() {
        let (mut world, content) = detail_refresh_world(
            7,
            Some(favorited_musiclist("favorite-a", ContentSyncState::Dirty, None)),
        );
        let refreshed = favorited_musiclist(
            "favorite-a",
            ContentSyncState::Synced,
            Some(TrackResolutionSummary {
                total_count: 4,
                resolved_count: 3,
                unavailable_count: 1,
            }),
        );

        assert!(apply_favorited_detail_refresh_if_current(
            &mut world,
            "favorite-a",
            7,
            refreshed,
        ));

        let data = &world
            .get::<MusiclistDetailDialogContent>(content.expect("content entity"))
            .expect("content should remain")
            .data;
        let DetailDialogData::Favorited { musiclist } = data else {
            panic!("refreshed detail should remain favorited");
        };
        let meta = FavoritedSyncMetaDto::from_source(musiclist.source_data.as_ref().expect("favorite source"))
            .expect("favorited sync metadata");
        assert_eq!(meta.content_sync_state, ContentSyncState::Synced);
        assert_eq!(meta.last_track_resolution.expect("resolution").resolved_count, 3);
    }

    #[test]
    fn favorited_detail_refresh_ignores_other_target_closed_and_stale_generation() {
        let refreshed = favorited_musiclist("favorite-a", ContentSyncState::Synced, None);

        let (mut other_target, _) = detail_refresh_world(
            7,
            Some(favorited_musiclist("favorite-b", ContentSyncState::Dirty, None)),
        );
        assert!(!apply_favorited_detail_refresh_if_current(
            &mut other_target,
            "favorite-a",
            7,
            refreshed.clone(),
        ));

        let (mut closed, _) = detail_refresh_world(7, None);
        assert!(!apply_favorited_detail_refresh_if_current(
            &mut closed,
            "favorite-a",
            7,
            refreshed.clone(),
        ));

        let (mut stale, _) = detail_refresh_world(
            8,
            Some(favorited_musiclist("favorite-a", ContentSyncState::Dirty, None)),
        );
        assert!(!apply_favorited_detail_refresh_if_current(
            &mut stale,
            "favorite-a",
            7,
            refreshed,
        ));
    }

    #[tokio::test]
    async fn catalog_update_favorite_detail_starts_review_and_refreshes_only_from_committed_notice() {
        // T2/default: generated Invoke replies and the committed-notice observer
        // must cooperate in ECS. A pure projection cannot catch a premature
        // success or a missing reread; no platform runtime or IO is initialized.
        use crate::ui::{ui_event::FavoritedContentChanged, widget::catalog_update_dialog::PresentCatalogUpdate};
        use lianyin_share::structs::catalog_metadata::{
            CatalogUpdateCounts, CatalogUpdatePhase, CatalogUpdateTarget, CatalogUpdateView,
        };
        use lianyin_share::structs::emit::{FavoriteContentUpdateKind, FavoritedContentUpdatedMsg};
        #[derive(Resource, Default)]
        struct Presented(Vec<CatalogUpdateView>);
        let mut app = App::new();
        app.insert_resource(build_i18n("en"))
            .insert_resource(MusiclistDetailDialogState { generation: 3 })
            .init_resource::<super::FavoritedDetailReadState>()
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<Presented>()
            .add_observer(capture_async_task)
            .add_observer(super::on_favorited_detail_changed)
            .add_observer(|event: On<PresentCatalogUpdate>, mut presented: ResMut<Presented>| {
                presented.0.push(event.0.clone())
            });
        let tab_bar = app.world_mut().spawn(ui_widget::TabBar { active_index: 0 }).id();
        let content = app
            .world_mut()
            .spawn(MusiclistDetailDialogContent {
                tab_bar,
                data: DetailDialogData::Favorited {
                    musiclist: favorited_musiclist("favorite-a", ContentSyncState::Dirty, None),
                },
            })
            .id();
        let button = app.world_mut().spawn_empty().id();
        let started = CatalogUpdateView {
            operation_id: "operation".into(),
            request_id: "request".into(),
            target: CatalogUpdateTarget::Musiclist("favorite-a".into()),
            display_name: "Favorite".into(),
            source: lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer {
                endpoint_id: "peer".into(),
            },
            revision: 1,
            phase: CatalogUpdatePhase::Fetching,
            counts: CatalogUpdateCounts::default(),
            enumeration_complete: false,
            failure: None,
            differences: Vec::new(),
            failed_scopes: Vec::new(),
        };
        let response = started.clone();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::SyncFavoritedMusiclist(reply, params)) = ivk_rx.recv().await else {
                panic!("manual update invoke expected")
            };
            assert_eq!(params.musiclist_id, "favorite-a");
            reply.send(Ok(response)).unwrap();
            ivk_rx
        });
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        let run = sync_favorited_detail_task("favorite-a".into(), 3, button, i18n)
            .0
            .take()
            .unwrap();
        run(InvokeSender { ivk_tx }).await.unwrap().apply(app.world_mut());
        let mut first_receiver = responder.await.unwrap();
        app.world_mut().flush();
        assert!(
            first_receiver.try_recv().is_err(),
            "starting an update must not reread the favorite"
        );
        assert!(
            app.world().resource::<CapturedAsyncTasks>().0.is_empty(),
            "no reread is queued before a committed notice"
        );
        assert_eq!(app.world().resource::<Presented>().0, vec![started]);
        let DetailDialogData::Favorited { musiclist } =
            &app.world().get::<MusiclistDetailDialogContent>(content).unwrap().data
        else {
            panic!("favorite detail")
        };
        assert_eq!(
            musiclist.source_data.as_ref().unwrap().content_sync_state,
            ContentSyncState::Dirty
        );
        app.world_mut()
            .trigger(FavoritedContentChanged(FavoritedContentUpdatedMsg {
                update_kind: FavoriteContentUpdateKind::SyncMetaChanged,
                content_type: lianyin_share::structs::sharing::SharedContentType::Musiclist,
                local_musiclist_id: Some("favorite-a".into()),
                origin_endpoint_id: "peer".into(),
                origin_id: "remote".into(),
                favorite: None,
                sync_meta: None,
                track_resolution: None,
            }));
        app.world_mut().flush();
        let run = app
            .world_mut()
            .resource_mut::<CapturedAsyncTasks>()
            .0
            .pop()
            .unwrap()
            .0
            .take()
            .unwrap();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::GetMusiclist(reply, params)) = ivk_rx.recv().await else {
                panic!("committed source reread expected")
            };
            assert_eq!(params.id, "favorite-a");
            reply
                .send(Ok(GetMusiclistReturn {
                    music_list: favorited_musiclist("favorite-a", ContentSyncState::Synced, None),
                    music_ids: Vec::new(),
                    resolved_cover_hash: String::new(),
                    can_delete: false,
                    can_rename: false,
                }))
                .unwrap();
        });
        run(InvokeSender { ivk_tx }).await.unwrap().apply(app.world_mut());
        responder.await.unwrap();
        let DetailDialogData::Favorited { musiclist } =
            &app.world().get::<MusiclistDetailDialogContent>(content).unwrap().data
        else {
            panic!("favorite detail")
        };
        assert_eq!(
            musiclist.source_data.as_ref().unwrap().content_sync_state,
            ContentSyncState::Synced
        );
    }

    #[test]
    fn active_favorite_section_rebuilds_with_refreshed_partial_counts() {
        let mut app = dialog_test_app();
        app.add_observer(on_musiclist_detail_tab_changed);
        app.insert_resource(MusiclistDetailDialogState { generation: 5 });
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Favorited {
                musiclist: favorited_musiclist("favorite-a", ContentSyncState::Dirty, None),
            },
        );
        app.update();
        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("favorited detail should have one tab bar");
        app.world_mut()
            .get_mut::<ui_widget::TabBar>(tab_bar)
            .expect("tab bar state")
            .active_index = 2;
        app.world_mut().commands().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 2,
        });
        app.update();

        assert!(apply_favorited_detail_refresh_if_current(
            app.world_mut(),
            "favorite-a",
            5,
            favorited_musiclist(
                "favorite-a",
                ContentSyncState::Synced,
                Some(TrackResolutionSummary {
                    total_count: 6,
                    resolved_count: 4,
                    unavailable_count: 2,
                }),
            ),
        ));
        app.update();

        let i18n = app.world().resource::<crate::i18n::I18n>();
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("resolved", 4_i64);
        args.set("total", 6_i64);
        let partial = i18n.t_args("musiclist-sync-state-partial", &args);
        assert!(texts_below::<MusiclistDetailDialogSection>(&mut app).contains(&partial));
    }

    fn dialog_test_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins((AssetPlugin::default(), bevy::scene::ScenePlugin, SvgPlugin));
        app.init_resource::<Assets<Image>>();
        app.insert_resource(build_i18n("en"));
        app.insert_resource(crate::ui::viewport::ViewportSize::Medium);
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.world_mut().spawn(PopupLayer);
        app
    }

    fn dialog_cover_bindings(app: &mut App, data: DetailDialogData) -> Vec<(String, Option<RemoteCoverContext>)> {
        spawn_detail_dialog(app.world_mut(), data);
        app.update();
        let mut query = app.world_mut().query::<&PooledCardCover>();
        query
            .iter(app.world())
            .map(|cover| (cover.cover_hash.clone(), cover.remote_context.clone()))
            .collect()
    }

    fn local_dialog_data(name: &str) -> DetailDialogData {
        DetailDialogData::Local {
            can_delete: true,
            name_owner: None,
            musiclist: MusicList {
                id: "local-list".to_string(),
                name: name.to_string(),
                kind: ListKind::Collection,
                ..MusicList::default()
            },
            can_rename: true,
        }
    }

    #[test]
    fn local_detail_delete_uses_backend_authority_and_existing_confirmation_event() {
        use super::super::musiclist::OpenDeleteMusiclistDialog;
        #[derive(Resource, Default)]
        struct DeleteRequests(Vec<(String, String)>);

        for can_delete in [false, true] {
            let mut app = dialog_test_app();
            app.init_resource::<MusiclistDetailSaveState>()
                .init_resource::<DeleteRequests>()
                .init_resource::<CapturedAsyncTasks>()
                .add_plugins((crate::plugin::async_task::AsyncTaskPlugin, ui_widget::DialogPlugin))
                .add_observer(capture_async_task)
                .add_observer(
                    |event: On<OpenDeleteMusiclistDialog>, mut requests: ResMut<DeleteRequests>| {
                        requests
                            .0
                            .push((event.musiclist_id.clone(), event.musiclist_name.clone()));
                    },
                );
            let mut data = local_dialog_data("Keep until confirmed");
            if let DetailDialogData::Local {
                can_delete: allowed, ..
            } = &mut data
            {
                *allowed = can_delete;
            }
            spawn_detail_dialog(app.world_mut(), data);
            app.update();
            let i18n = app.world().resource::<crate::i18n::I18n>().clone();
            let mut expected = vec![i18n.t("close"), i18n.t("save")];
            if can_delete {
                expected.insert(0, i18n.t("delete"));
            }
            assert_eq!(texts_below::<ui_widget::DialogFooter>(&mut app), expected);
            if can_delete {
                let delete = button_with_label(&mut app, &i18n.t("delete"));
                app.world_mut().trigger(Activate { entity: delete });
                app.update();
                app.update();
                app.update();
                assert_eq!(
                    app.world().resource::<DeleteRequests>().0,
                    vec![("local-list".into(), "Keep until confirmed".into())]
                );
                assert!(
                    app.world().resource::<CapturedAsyncTasks>().0.is_empty(),
                    "opening confirmation must not delete the playlist"
                );
            }
        }
    }

    #[test]
    fn default_favorites_rename_ui_default_local_name_is_readonly_but_other_fields_remain_editable() {
        let mut app = dialog_test_app();
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Local {
                can_delete: false,
                name_owner: None,
                musiclist: MusicList {
                    id: "device:Favorites".to_string(),
                    name: "Favorites".to_string(),
                    kind: ListKind::Collection,
                    ..MusicList::default()
                },
                can_rename: false,
            },
        );
        app.update();

        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailNameInput>>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailDescriptionInput>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailNoteInput>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailCoverSelectButton>>()
                .iter(app.world())
                .count(),
            1
        );
    }

    #[test]
    fn default_favorites_rename_ui_default_local_keeps_sharing_and_export_available() {
        let mut app = dialog_test_app();
        app.add_observer(on_musiclist_detail_tab_changed);
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Local {
                can_delete: false,
                name_owner: None,
                musiclist: MusicList {
                    id: "device:Favorites".to_string(),
                    name: "Favorites".to_string(),
                    kind: ListKind::Collection,
                    ..MusicList::default()
                },
                can_rename: false,
            },
        );
        app.update();
        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("default detail tab bar");
        app.world_mut().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 1,
        });
        app.update();

        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<MlShareSwitch>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ExportMusiclistButton>>()
                .iter(app.world())
                .count(),
            1
        );
    }

    #[test]
    fn default_favorites_rename_ui_ordinary_local_name_remains_editable() {
        let mut app = dialog_test_app();
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Ordinary"));
        app.update();
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailNameInput>>()
                .iter(app.world())
                .count(),
            1
        );
    }

    #[test]
    fn default_favorites_rename_ui_favorited_and_remote_policy_remains_readonly() {
        let mut favorited = dialog_test_app();
        spawn_detail_dialog(
            favorited.world_mut(),
            DetailDialogData::Favorited {
                musiclist: favorited_musiclist("favorite-a", ContentSyncState::Synced, None),
            },
        );
        favorited.update();
        assert_eq!(
            favorited
                .world_mut()
                .query_filtered::<Entity, With<DetailNameInput>>()
                .iter(favorited.world())
                .count(),
            0
        );
        assert_eq!(
            favorited
                .world_mut()
                .query_filtered::<Entity, With<DetailNoteInput>>()
                .iter(favorited.world())
                .count(),
            1
        );

        let mut remote = dialog_test_app();
        spawn_detail_dialog(
            remote.world_mut(),
            DetailDialogData::Remote {
                endpoint_id: "endpoint-a".to_string(),
                display_name: "Remote".to_string(),
                remote_musiclist_id: "remote-list".to_string(),
                musiclist: MusicList::default(),
                revision_id: "sha256:revision".to_string(),
                resolved_cover_hash: String::new(),
            },
        );
        remote.update();
        assert_eq!(
            remote
                .world_mut()
                .query_filtered::<Entity, With<DetailNameInput>>()
                .iter(remote.world())
                .count(),
            0
        );
        assert_eq!(
            remote
                .world_mut()
                .query_filtered::<Entity, With<DetailNoteInput>>()
                .iter(remote.world())
                .count(),
            0
        );
    }

    fn texts_below<M: Component>(app: &mut App) -> Vec<String> {
        let roots: Vec<Entity> = app
            .world_mut()
            .query_filtered::<Entity, With<M>>()
            .iter(app.world())
            .collect();
        let mut query = app.world_mut().query::<(Entity, &Text)>();
        query
            .iter(app.world())
            .filter(|(entity, _)| {
                roots.iter().any(|root| {
                    let mut current = *entity;
                    loop {
                        if current == *root {
                            break true;
                        }
                        let Some(parent) = app.world().get::<ChildOf>(current) else {
                            break false;
                        };
                        current = parent.parent();
                    }
                })
            })
            .map(|(_, text)| text.0.clone())
            .collect()
    }

    #[test]
    fn short_revision_uses_the_first_eight_unicode_characters_and_keeps_short_values() {
        assert_eq!(short_revision("甲乙丙丁戊己庚辛壬癸"), "甲乙丙丁戊己庚辛");
        assert_eq!(short_revision("短版本"), "短版本");
    }

    #[test]
    fn short_revision_removes_only_the_exact_sha256_prefix() {
        assert_eq!(short_revision("sha256:0123456789abcdef"), "01234567");
        assert_eq!(short_revision("sha256:甲乙丙丁戊己庚辛壬"), "甲乙丙丁戊己庚辛");
        assert_eq!(short_revision("SHA256:0123456789abcdef"), "SHA256:0");
    }

    // T2: real modal open/close/retry and Invoke replies; no network or device.
    #[tokio::test]
    async fn detail_read_failure_retries_in_same_modal_and_close_drops_late_result() {
        let mut app = dialog_test_app();
        app.add_plugins(ui_widget::DialogPlugin)
            .init_resource::<MusiclistDetailDialogState>()
            .init_resource::<CapturedAsyncTasks>()
            .add_observer(on_open_musiclist_detail_dialog)
            .add_observer(capture_async_task);
        app.world_mut().trigger(OpenMusiclistDetailDialog {
            target: MusiclistDetailDialogTarget::Remote {
                endpoint_id: "peer".into(),
                display_name: "Source".into(),
                musiclist_id: "remote".into(),
                musiclist_name: "Mix".into(),
                loaded_detail: None,
            },
        });
        app.update();
        let root = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
            .single(app.world())
            .unwrap();
        assert!(
            texts_below::<ui_widget::DialogOverlay>(&mut app)
                .iter()
                .any(|text| text == "Loading...")
        );
        async fn complete_read(app: &mut App, fail: bool) -> bevy::ecs::world::CommandQueue {
            let task = app
                .world_mut()
                .resource_mut::<CapturedAsyncTasks>()
                .0
                .remove(0)
                .0
                .take()
                .unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let run = tokio::spawn(task(InvokeSender { ivk_tx }));
            let Some(Ivk::GetRemoteMusiclistDetail(reply, _)) = rx.recv().await else {
                panic!("remote read")
            };
            reply
                .send(if fail {
                    Err(anyhow::anyhow!("synthetic read failure"))
                } else {
                    Ok(GetRemoteMusiclistDetailReturn {
                        music_list: MusicList {
                            id: "remote".into(),
                            name: "Ready Mix".into(),
                            ..default()
                        },
                        music_ids: vec![],
                        resolved_cover_hash: String::new(),
                        revision_id: "revision".into(),
                    })
                })
                .unwrap();
            run.await.unwrap().unwrap()
        }
        complete_read(&mut app, true).await.apply(app.world_mut());
        assert!(
            texts_below::<ui_widget::DialogOverlay>(&mut app)
                .iter()
                .any(|text| text == "Retry")
        );
        let retry_text = app
            .world_mut()
            .query::<(Entity, &Text)>()
            .iter(app.world())
            .find(|(_, text)| text.0 == "Retry")
            .unwrap()
            .0;
        let retry = app.world().get::<ChildOf>(retry_text).unwrap().parent();
        app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
        app.update();
        assert!(app.world().get_entity(root).is_ok());
        let mut late = complete_read(&mut app, false).await;
        app.world_mut().trigger(ui_widget::RequestDialogClose { entity: root });
        app.update();
        assert!(app.world().get_entity(root).is_err());
        late.apply(app.world_mut());
        app.update();
        assert!(
            app.world_mut()
                .query_filtered::<(), With<ui_widget::DialogOverlay>>()
                .iter(app.world())
                .next()
                .is_none()
        );
    }

    #[tokio::test]
    async fn remote_detail_open_paths_load_cards_reuse_snapshots_and_ignore_stale_results() {
        let mut app = dialog_test_app();
        app.init_resource::<MusiclistDetailDialogState>()
            .init_resource::<CapturedAsyncTasks>()
            .add_observer(on_open_musiclist_detail_dialog)
            .add_observer(capture_async_task);

        app.world_mut().trigger(OpenMusiclistDetailDialog {
            target: MusiclistDetailDialogTarget::Remote {
                endpoint_id: "endpoint-stale".to_string(),
                display_name: "Stale source".to_string(),
                musiclist_id: "remote-stale".to_string(),
                musiclist_name: "Stale remote".to_string(),
                loaded_detail: None,
            },
        });
        app.update();
        let mut stale_task = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.remove(0);
        let run_stale = stale_task
            .0
            .take()
            .expect("card target should schedule remote detail load");

        app.world_mut().trigger(OpenMusiclistDetailDialog {
            target: MusiclistDetailDialogTarget::Remote {
                endpoint_id: "endpoint-current".to_string(),
                display_name: "Current source".to_string(),
                musiclist_id: "remote-current".to_string(),
                musiclist_name: "Current remote".to_string(),
                loaded_detail: Some(LoadedRemoteMusiclistDetail {
                    musiclist: MusicList {
                        id: "local-snapshot".to_string(),
                        name: "Loaded snapshot".to_string(),
                        ..MusicList::default()
                    },
                    revision_id: "sha256:current-revision".to_string(),
                    resolved_cover_hash: "current-cover".to_string(),
                }),
            },
        });
        app.update();

        assert!(
            app.world().resource::<CapturedAsyncTasks>().0.is_empty(),
            "loaded snapshot target must not schedule another remote request"
        );
        let current_texts: Vec<String> = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect();
        assert!(current_texts.contains(&"Loaded snapshot".to_string()));

        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let invocation = tokio::spawn(run_stale(InvokeSender { ivk_tx }));
        let Ivk::GetRemoteMusiclistDetail(reply, params) = ivk_rx.recv().await.expect("remote detail invoke") else {
            panic!("card target should invoke remote detail load");
        };
        assert_eq!(params.endpoint_id, "endpoint-stale");
        assert_eq!(params.musiclist_id, "remote-stale");
        reply
            .send(Ok(GetRemoteMusiclistDetailReturn {
                music_list: MusicList {
                    id: "remote-stale".to_string(),
                    name: "Stale result".to_string(),
                    ..MusicList::default()
                },
                music_ids: Vec::new(),
                resolved_cover_hash: "stale-cover".to_string(),
                revision_id: "sha256:stale-revision".to_string(),
            }))
            .expect("remote detail reply");
        let mut stale_cq = invocation
            .await
            .expect("remote detail task should not panic")
            .expect("remote detail task should return commands");
        stale_cq.apply(app.world_mut());
        app.update();

        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
                .iter(app.world())
                .count(),
            1
        );
        let final_texts: Vec<String> = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect();
        assert!(final_texts.contains(&"Loaded snapshot".to_string()));
        assert!(!final_texts.contains(&"Stale result".to_string()));
    }

    #[test]
    fn remote_detail_shows_device_name_and_short_revision() {
        let mut app = dialog_test_app();
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Remote {
                endpoint_id: "opaque-endpoint-id".to_string(),
                display_name: "Living Room".to_string(),
                remote_musiclist_id: "remote-list".to_string(),
                musiclist: MusicList {
                    id: "remote-list".to_string(),
                    name: "Remote".to_string(),
                    ..MusicList::default()
                },
                revision_id: "甲乙丙丁戊己庚辛壬癸".to_string(),
                resolved_cover_hash: String::new(),
            },
        );
        app.update();

        let texts: Vec<String> = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect();
        assert!(texts.iter().any(|text| text == "Living Room"));
        assert!(texts.iter().any(|text| text == "甲乙丙丁戊己庚辛"));
        assert!(!texts.iter().any(|text| text == "opaque-endpoint-id"));
    }

    #[test]
    fn remote_detail_uses_one_readonly_basic_tab_and_omits_note() {
        let mut app = dialog_test_app();
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Remote {
                endpoint_id: "opaque-endpoint-id".to_string(),
                display_name: "Living Room".to_string(),
                remote_musiclist_id: "remote-list".to_string(),
                musiclist: MusicList {
                    id: "remote-list".to_string(),
                    name: "Remote Mix".to_string(),
                    description: "Public description".to_string(),
                    note: "private note must be omitted".to_string(),
                    cover: "raw-cover".to_string(),
                    ..MusicList::default()
                },
                revision_id: "sha256:0123456789abcdef".to_string(),
                resolved_cover_hash: "resolved-cover".to_string(),
            },
        );
        app.update();

        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
                .iter(app.world())
                .count(),
            1,
            "remote detail should expose exactly one tab bar"
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailNameInput>>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailDescriptionInput>>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailNoteInput>>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<DetailCoverSelectButton>>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<PooledCardCover>>()
                .iter(app.world())
                .count(),
            1,
            "remote Basic should retain a readonly cover preview"
        );
        let cover = app
            .world_mut()
            .query::<&PooledCardCover>()
            .single(app.world())
            .expect("remote Basic should expose one cover binding");
        assert_eq!(cover.cover_hash, "resolved-cover");
        assert_eq!(
            cover.remote_context,
            Some(RemoteCoverContext {
                endpoint_id: "opaque-endpoint-id".to_string(),
                remote_library_id: "remote-list".to_string(),
            })
        );

        let texts: Vec<String> = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect();
        for expected in [
            i18n.t("musiclist-detail-basic"),
            "Remote Mix".to_string(),
            "Public description".to_string(),
            "Living Room".to_string(),
            "01234567".to_string(),
        ] {
            assert!(texts.contains(&expected), "missing readonly Basic value: {expected}");
        }
        assert!(!texts.contains(&"private note must be omitted".to_string()));
        assert!(!texts.contains(&i18n.t("musiclist-field-note")));
        assert!(!texts.contains(&i18n.t("musiclist-save-note")));
    }

    #[test]
    fn remote_detail_cover_falls_back_to_musiclist_cover_when_resolved_cover_is_empty() {
        let mut app = dialog_test_app();
        let bindings = dialog_cover_bindings(
            &mut app,
            DetailDialogData::Remote {
                endpoint_id: "endpoint-a".to_string(),
                display_name: "Remote".to_string(),
                remote_musiclist_id: "remote-list".to_string(),
                musiclist: MusicList {
                    id: "local-snapshot".to_string(),
                    cover: "raw-cover".to_string(),
                    ..MusicList::default()
                },
                revision_id: "revision".to_string(),
                resolved_cover_hash: String::new(),
            },
        );

        assert_eq!(
            bindings,
            vec![(
                "raw-cover".to_string(),
                Some(RemoteCoverContext {
                    endpoint_id: "endpoint-a".to_string(),
                    remote_library_id: "remote-list".to_string(),
                }),
            )]
        );
    }

    #[tokio::test]
    async fn catalog_update_remote_detail_favorite_presents_initial_operation_and_clone_uses_remote_id() {
        use crate::ui::widget::catalog_update_dialog::PresentCatalogUpdate;
        use lianyin_share::structs::{
            catalog_metadata::{
                CatalogUpdateCounts, CatalogUpdateFailedScope, CatalogUpdateFailedScopeKind, CatalogUpdatePhase,
                CatalogUpdateTarget, CatalogUpdateView,
            },
            invoke::{CatalogInitialUpdate, CatalogMusiclistCreated},
        };
        #[derive(Resource, Default)]
        struct Presented(Vec<CatalogUpdateView>);
        let mut app = dialog_test_app();
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        app.init_resource::<MusiclistDetailActionState>()
            .init_resource::<CapturedAsyncTasks>()
            .add_observer(capture_async_task);
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Remote {
                endpoint_id: "endpoint-a".to_string(),
                display_name: "Remote".to_string(),
                remote_musiclist_id: "remote-list".to_string(),
                musiclist: MusicList {
                    id: "local-snapshot".to_string(),
                    name: "Remote snapshot".to_string(),
                    ..MusicList::default()
                },
                revision_id: "revision".to_string(),
                resolved_cover_hash: String::new(),
            },
        );
        app.update();

        app.init_resource::<Presented>().add_observer(
            |event: On<PresentCatalogUpdate>, mut presented: ResMut<Presented>| {
                presented.0.push(event.0.clone());
            },
        );
        let favorite_button = button_with_label(&mut app, &i18n.t("musiclist-favorite"));
        app.world_mut().trigger(Activate {
            entity: favorite_button,
        });
        app.update();
        let mut favorite_task = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.remove(0);
        let run_favorite = favorite_task.0.take().expect("favorite button should schedule a task");
        let (favorite_tx, mut favorite_rx) = tokio::sync::mpsc::channel(1);
        let favorite_invocation = tokio::spawn(run_favorite(InvokeSender { ivk_tx: favorite_tx }));
        let Ivk::FavoriteRemoteMusiclist(reply, params) = favorite_rx.recv().await.expect("favorite remote invoke")
        else {
            panic!("favorite footer button should invoke remote favorite");
        };
        assert_eq!(params.endpoint_id, "endpoint-a");
        assert_eq!(params.musiclist_id, "remote-list");
        // The generated Invoke transport is substituted; the actual button,
        // async action and completion callback own the handoff to the common dialog.
        let initial = CatalogUpdateView {
            operation_id: "initial-favorite-operation".into(),
            request_id: "initial-favorite-request".into(),
            target: CatalogUpdateTarget::Musiclist("favorite-local".into()),
            display_name: "Remote snapshot".into(),
            source: lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer {
                endpoint_id: "endpoint-a".into(),
            },
            revision: 4,
            phase: CatalogUpdatePhase::Finished,
            counts: CatalogUpdateCounts {
                failed: 1,
                ..Default::default()
            },
            enumeration_complete: true,
            failure: None,
            differences: Vec::new(),
            failed_scopes: vec![CatalogUpdateFailedScope {
                kind: CatalogUpdateFailedScopeKind::Details,
                display_name: "Remote snapshot".into(),
                count: 1,
            }],
        };
        reply
            .send(Ok(CatalogMusiclistCreated {
                musiclist_id: "favorite-local".into(),
                initial_update: CatalogInitialUpdate::Started(initial.clone()),
            }))
            .expect("favorite reply");
        favorite_invocation
            .await
            .expect("favorite task should not panic")
            .expect("favorite task should return commands")
            .apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Presented>().0, vec![initial]);

        let clone_button = button_with_label(&mut app, &i18n.t("musiclist-clone"));
        app.world_mut().trigger(Activate { entity: clone_button });
        app.update();
        let mut clone_task = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.remove(0);
        let run_clone = clone_task.0.take().expect("save locally button should schedule a task");
        let (clone_tx, mut clone_rx) = tokio::sync::mpsc::channel(1);
        let clone_invocation = tokio::spawn(run_clone(InvokeSender { ivk_tx: clone_tx }));
        let Ivk::CloneRemoteMusiclist(reply, params) = clone_rx.recv().await.expect("clone remote invoke") else {
            panic!("save locally footer button should invoke remote clone");
        };
        assert_eq!(params.endpoint_id, "endpoint-a");
        assert_eq!(params.musiclist_id, "remote-list");
        reply.send(Ok("cloned-local".to_string())).expect("clone reply");
        let _clone_cq = clone_invocation
            .await
            .expect("clone task should not panic")
            .expect("clone task should return commands");
    }

    #[test]
    fn favorited_update_and_unfavorite_actions_only_appear_in_favorite_tab() {
        let mut app = dialog_test_app();
        app.add_observer(on_musiclist_detail_tab_changed);
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        let update = i18n.t("musiclist-sync");
        let unfavorite = i18n.t("musiclist-unfavorite");
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Favorited {
                musiclist: MusicList {
                    id: "favorite-list".to_string(),
                    name: "Favorited".to_string(),
                    ..MusicList::default()
                },
            },
        );
        app.update();

        let basic_texts = texts_below::<MusiclistDetailDialogSection>(&mut app);
        assert!(!basic_texts.contains(&update));
        assert!(!basic_texts.contains(&unfavorite));

        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("favorited detail dialog should have one tab bar");
        app.world_mut().commands().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 2,
        });
        app.update();

        let favorite_texts = texts_below::<MusiclistDetailDialogSection>(&mut app);
        assert!(favorite_texts.contains(&update));
        assert!(favorite_texts.contains(&unfavorite));
    }

    #[test]
    fn favorited_footer_contains_only_close_and_confirm() {
        let mut app = dialog_test_app();
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Favorited {
                musiclist: MusicList {
                    id: "favorite-list".to_string(),
                    name: "Favorited".to_string(),
                    ..MusicList::default()
                },
            },
        );
        app.update();

        let footer_texts = texts_below::<ui_widget::DialogFooter>(&mut app);
        assert_eq!(footer_texts, vec![i18n.t("close"), i18n.t("confirm")]);
    }

    #[test]
    fn local_preview_keeps_collection_export_without_device_sharing() {
        let mut app = dialog_test_app();
        app.insert_resource(crate::FrontendStartupOptions {
            local_preview: true,
            ..default()
        });
        app.add_observer(on_musiclist_detail_tab_changed);
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Local collection"));
        app.update();
        let world = app.world_mut();
        let tab_bar = world
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(world)
            .unwrap();
        world.trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 1,
        });
        app.update();
        let world = app.world_mut();
        assert!(world.query::<&ExportMusiclistButton>().single(world).is_ok());
        assert_eq!(world.query::<&MlShareSwitch>().iter(world).count(), 0);
    }

    #[test]
    fn switching_detail_tab_keeps_the_previous_section_hidden() {
        let mut app = dialog_test_app();
        app.add_observer(on_musiclist_detail_tab_changed);
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Original name"));
        app.update();

        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("local detail dialog should have one tab bar");
        app.world_mut().commands().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 1,
        });
        app.update();

        let mut sections = app.world_mut().query::<(
            &crate::ui::widget::section_tabs::RetainedSection<super::DetailSection>,
            &Node,
        )>();
        assert_eq!(sections.iter(app.world()).count(), 2);
        assert!(
            sections
                .iter(app.world())
                .any(|(section, node)| { section.0 == super::DetailSection::Basic && node.display == Display::None })
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<MlShareSwitch>>()
                .iter(app.world())
                .count(),
            1
        );
    }

    #[test]
    fn switching_back_to_basic_rebuilds_inputs_from_current_draft() {
        let mut app = dialog_test_app();
        app.add_observer(on_musiclist_detail_tab_changed);
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Original name"));
        app.update();

        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("local detail dialog should have one tab bar");
        let input = app
            .world_mut()
            .query_filtered::<Entity, With<DetailNameInput>>()
            .single(app.world())
            .expect("basic section should have one name input");
        app.world_mut()
            .entity_mut(input)
            .get_mut::<ui_widget::TextInputValue>()
            .expect("name input should carry its value")
            .0 = "Unconfirmed edit".to_string();

        for index in [1, 0] {
            app.world_mut().commands().trigger(ui_widget::TabChanged {
                tab_bar_entity: tab_bar,
                index,
            });
            app.update();
        }

        let name = app
            .world_mut()
            .query_filtered::<&ui_widget::TextInputValue, With<DetailNameInput>>()
            .single(app.world())
            .expect("rebuilt basic section should have one name input");
        assert_eq!(name.0, "Unconfirmed edit");
    }

    #[test]
    fn switching_detail_tab_resets_dialog_body_scroll_to_top() {
        let mut app = dialog_test_app();
        app.add_observer(on_musiclist_detail_tab_changed);
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Original name"));
        app.update();

        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("local detail dialog should have one tab bar");
        let dialog_body = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::DialogBody>>()
            .single(app.world())
            .expect("detail dialog should have one scrollable body");
        app.world_mut()
            .entity_mut(dialog_body)
            .get_mut::<ScrollPosition>()
            .expect("dialog body should carry scroll state")
            .0 = Vec2::new(0.0, 120.0);

        app.world_mut().commands().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 1,
        });
        app.update();

        let scroll = app
            .world()
            .get::<ScrollPosition>(dialog_body)
            .expect("dialog body should retain scroll state");
        assert_eq!(scroll.0, Vec2::ZERO);
    }

    #[test]
    fn apply_edit_inputs_rejects_blank_name() {
        let musiclist = MusicList {
            name: "Existing".to_string(),
            description: "old".to_string(),
            note: "old note".to_string(),
            ..MusicList::default()
        };

        let updated = apply_edit_inputs(
            musiclist,
            Some(String::new()),
            Some("new description".to_string()),
            Some("new note".to_string()),
        );

        assert!(matches!(
            updated,
            Err(lianyin_share::user_text::UserTextValidationError::Empty)
        ));
    }

    #[test]
    fn apply_note_input_updates_only_note() {
        let musiclist = MusicList {
            name: "Existing name".to_string(),
            description: "Existing description".to_string(),
            note: "old note".to_string(),
            cover: "existing-cover".to_string(),
            ..MusicList::default()
        };

        let updated = apply_note_input(musiclist, Some("new note".to_string())).expect("valid note");

        assert_eq!(updated.name, "Existing name");
        assert_eq!(updated.description, "Existing description");
        assert_eq!(updated.cover, "existing-cover");
        assert_eq!(updated.note, "new note");
    }

    #[test]
    fn favorited_save_note_payload_does_not_change_readonly_remote_fields() {
        let musiclist = MusicList {
            id: "favorite-local".to_string(),
            name: "Remote name".to_string(),
            description: "Remote public description".to_string(),
            note: "old private note".to_string(),
            cover: "remote-cover".to_string(),
            shared: true,
            source_mode: Some("favorite".to_string()),
            baseline_revision: 42,
            music_count: 12,
            ..MusicList::default()
        };

        let updated =
            apply_note_input(musiclist.clone(), Some("new private note".to_string())).expect("valid private note");

        assert_eq!(updated.name, musiclist.name);
        assert_eq!(updated.description, musiclist.description);
        assert_eq!(updated.cover, musiclist.cover);
        assert_eq!(updated.shared, musiclist.shared);
        assert_eq!(updated.source_mode, musiclist.source_mode);
        assert_eq!(updated.source_data, musiclist.source_data);
        assert_eq!(updated.baseline_revision, musiclist.baseline_revision);
        assert_eq!(updated.music_count, musiclist.music_count);
        assert_eq!(updated.note, "new private note");
    }

    #[test]
    fn local_detail_dialog_basic_cover_binds_musiclist_cover() {
        let mut app = dialog_test_app();
        let bindings = dialog_cover_bindings(
            &mut app,
            DetailDialogData::Local {
                can_delete: false,
                name_owner: None,
                musiclist: MusicList {
                    id: "local-list".to_string(),
                    name: "Local".to_string(),
                    cover: "local-cover".to_string(),
                    ..MusicList::default()
                },
                can_rename: true,
            },
        );

        assert_eq!(bindings, vec![("local-cover".to_string(), None)]);
    }

    #[test]
    fn favorited_detail_dialog_basic_cover_binds_resolved_snapshot() {
        let mut app = dialog_test_app();
        let bindings = dialog_cover_bindings(
            &mut app,
            DetailDialogData::Favorited {
                musiclist: MusicList {
                    id: "favorite-list".to_string(),
                    name: "Favorited".to_string(),
                    cover: "persisted-cover".to_string(),
                    source_data: Some(ContentSource {
                        auto_update: true,
                        origin_endpoint_id: "endpoint-a".to_string(),
                        origin_id: "remote-list".to_string(),
                        origin_display_name: "Remote Host".to_string(),
                        mode: SharedContentMode::Favorited,
                        resolved_cover_hash_snapshot: Some("snapshot-cover".to_string()),
                        updated_at: chrono::Utc::now(),
                        ..ContentSource::default()
                    }),
                    ..MusicList::default()
                },
            },
        );

        assert_eq!(
            bindings,
            vec![(
                "snapshot-cover".to_string(),
                Some(RemoteCoverContext {
                    endpoint_id: "endpoint-a".to_string(),
                    remote_library_id: "remote-list".to_string(),
                }),
            )]
        );
    }

    #[test]
    fn favorited_detail_dialog_basic_cover_carries_remote_context() {
        let mut app = dialog_test_app();
        let bindings = dialog_cover_bindings(
            &mut app,
            DetailDialogData::Favorited {
                musiclist: MusicList {
                    id: "favorite-list".to_string(),
                    name: "Favorited".to_string(),
                    cover: "persisted-cover".to_string(),
                    source_data: Some(ContentSource {
                        auto_update: true,
                        origin_endpoint_id: "endpoint-a".to_string(),
                        origin_id: "remote-list".to_string(),
                        origin_display_name: "Remote Host".to_string(),
                        mode: SharedContentMode::Favorited,
                        resolved_cover_hash_snapshot: Some("snapshot-cover".to_string()),
                        updated_at: chrono::Utc::now(),
                        ..ContentSource::default()
                    }),
                    ..MusicList::default()
                },
            },
        );

        assert_eq!(bindings.len(), 1);
        assert_eq!(
            bindings[0].1,
            Some(RemoteCoverContext {
                endpoint_id: "endpoint-a".to_string(),
                remote_library_id: "remote-list".to_string(),
            })
        );
    }

    #[test]
    fn favorite_refresh_access_revoked_is_retryable() {
        let meta = favorite_meta_with(
            FavoriteAccessState::AccessRevoked,
            FavoriteSourceState::Available,
            ContentSyncState::Synced,
        );

        assert_eq!(favorite_refresh_value_key(&meta), "musiclist-detail-refresh-available");
    }

    #[test]
    fn favorite_refresh_last_sync_access_revoked_is_retryable() {
        let mut meta = favorite_meta_with(
            FavoriteAccessState::Allowed,
            FavoriteSourceState::Available,
            ContentSyncState::Synced,
        );
        meta.last_sync_error = Some(lianyin_share::structs::sharing::SyncErrorKind::AccessRevoked);

        assert_eq!(favorite_refresh_value_key(&meta), "musiclist-detail-refresh-available");
    }

    #[test]
    fn favorite_refresh_last_sync_permission_denied_is_retryable() {
        let mut meta = favorite_meta_with(
            FavoriteAccessState::Allowed,
            FavoriteSourceState::Available,
            ContentSyncState::Synced,
        );
        meta.last_sync_error = Some(lianyin_share::structs::sharing::SyncErrorKind::PermissionDenied);

        assert_eq!(favorite_refresh_value_key(&meta), "musiclist-detail-refresh-available");
    }

    #[test]
    fn favorite_refresh_source_deleted_is_unavailable() {
        let meta = favorite_meta_with(
            FavoriteAccessState::Allowed,
            FavoriteSourceState::SourceDeleted,
            ContentSyncState::Synced,
        );

        assert_eq!(
            favorite_refresh_value_key(&meta),
            "musiclist-detail-refresh-unavailable"
        );
    }

    #[test]
    fn favorite_refresh_dirty_is_available() {
        let meta = favorite_meta_with(
            FavoriteAccessState::Allowed,
            FavoriteSourceState::Available,
            ContentSyncState::Dirty,
        );

        assert_eq!(favorite_refresh_value_key(&meta), "musiclist-detail-refresh-available");
    }

    #[test]
    fn favorite_refresh_synced_is_current() {
        let meta = favorite_meta_with(
            FavoriteAccessState::Allowed,
            FavoriteSourceState::Available,
            ContentSyncState::Synced,
        );

        assert_eq!(favorite_refresh_value_key(&meta), "musiclist-detail-refresh-current");
    }

    #[test]
    fn save_failure_restores_button_and_save_state() {
        let mut app = App::new();
        app.insert_resource(build_i18n("en"));
        let save_button = app.world_mut().spawn(InteractionDisabled).id();
        app.insert_resource(MusiclistDetailSaveState {
            in_flight: [(
                "musiclist-a".to_string(),
                MusiclistDetailSaveInFlight {
                    button_entity: save_button,
                    token: 1,
                },
            )]
            .into(),
            next_token: 2,
        });
        app.insert_resource(ToastMessages::default());
        app.add_observer(|event: On<ShowToast>, mut toasts: ResMut<ToastMessages>| {
            toasts.0.push(event.message.clone());
        });
        let i18n = build_i18n("en");

        finish_save_musiclist_failure(
            app.world_mut(),
            MusiclistDetailSaveGuard {
                musiclist_id: "musiclist-a".to_string(),
                button_entity: save_button,
                token: 1,
            },
            &i18n,
        );
        app.update();

        assert_eq!(
            app.world()
                .resource::<MusiclistDetailSaveState>()
                .in_flight
                .get("musiclist-a"),
            None
        );
        assert!(!app.world().entity(save_button).contains::<InteractionDisabled>());
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 1);
    }

    #[test]
    fn current_save_failure_from_closed_dialog_still_emits_toast() {
        let mut app = App::new();
        app.insert_resource(build_i18n("en"));
        app.insert_resource(ToastMessages::default());
        app.add_observer(|event: On<ShowToast>, mut toasts: ResMut<ToastMessages>| {
            toasts.0.push(event.message.clone());
        });
        let save_button = app.world_mut().spawn(InteractionDisabled).id();
        app.insert_resource(MusiclistDetailSaveState {
            in_flight: [(
                "musiclist-a".to_string(),
                MusiclistDetailSaveInFlight {
                    button_entity: save_button,
                    token: 1,
                },
            )]
            .into(),
            next_token: 2,
        });
        app.world_mut().despawn(save_button);
        let i18n = build_i18n("en");

        finish_save_musiclist_failure(
            app.world_mut(),
            MusiclistDetailSaveGuard {
                musiclist_id: "musiclist-a".to_string(),
                button_entity: save_button,
                token: 1,
            },
            &i18n,
        );
        app.update();

        assert_eq!(
            app.world()
                .resource::<MusiclistDetailSaveState>()
                .in_flight
                .get("musiclist-a"),
            None
        );
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 1);
    }

    #[test]
    fn save_gate_allows_only_one_in_flight_save() {
        let mut state = MusiclistDetailSaveState::default();
        let button = Entity::from_bits(1);

        let guard =
            try_begin_save_musiclist(&mut state, "musiclist-a".to_string(), button).expect("first save should begin");
        assert!(try_begin_save_musiclist(&mut state, "musiclist-a".to_string(), button).is_none());
        assert_eq!(guard.musiclist_id, "musiclist-a");
        assert_eq!(
            state.in_flight.get("musiclist-a"),
            Some(&MusiclistDetailSaveInFlight {
                button_entity: button,
                token: guard.token,
            })
        );
    }

    #[test]
    fn save_success_requests_refresh_for_the_saved_musiclist() {
        use crate::ui::widget::music_item_menu::MusiclistRefreshRequested;
        #[derive(Resource, Default)]
        struct RefreshTargets(Vec<String>);
        let mut app = App::new();
        app.init_resource::<MusiclistDetailSaveState>()
            .init_resource::<RefreshTargets>()
            .add_observer(
                |ev: On<MusiclistRefreshRequested>, mut targets: ResMut<RefreshTargets>| {
                    targets.0.push(ev.musiclist_id.clone());
                },
            );
        let button = app.world_mut().spawn_empty().id();
        let guard = try_begin_save_musiclist(
            &mut app.world_mut().resource_mut::<MusiclistDetailSaveState>(),
            "musiclist-a".into(),
            button,
        )
        .unwrap();
        finish_save_musiclist_success(app.world_mut(), guard, true);
        app.world_mut().flush();
        assert_eq!(app.world().resource::<RefreshTargets>().0, ["musiclist-a"]);
    }

    #[test]
    fn save_gate_allows_different_musiclists_in_parallel() {
        let mut state = MusiclistDetailSaveState::default();
        let first_button = Entity::from_bits(1);
        let second_button = Entity::from_bits(2);

        assert!(try_begin_save_musiclist(&mut state, "musiclist-a".to_string(), first_button).is_some());
        assert!(try_begin_save_musiclist(&mut state, "musiclist-b".to_string(), second_button).is_some());

        assert_eq!(state.in_flight.len(), 2);
    }

    #[test]
    fn save_gate_blocks_same_musiclist_reopen_while_previous_save_is_in_flight() {
        let mut state = MusiclistDetailSaveState::default();
        let old_save_button = Entity::from_bits(1);
        let new_save_button = Entity::from_bits(2);

        assert!(try_begin_save_musiclist(&mut state, "musiclist-a".to_string(), old_save_button).is_some());
        assert!(try_begin_save_musiclist(&mut state, "musiclist-a".to_string(), new_save_button).is_none());
    }

    #[test]
    fn stale_save_success_from_closed_dialog_does_not_close_current_dialog() {
        let mut app = App::new();
        let old_save_button = app.world_mut().spawn_empty().id();
        app.insert_resource(MusiclistDetailSaveState {
            in_flight: [(
                "musiclist-a".to_string(),
                MusiclistDetailSaveInFlight {
                    button_entity: old_save_button,
                    token: 1,
                },
            )]
            .into(),
            next_token: 2,
        });
        app.insert_resource(CloseDialogCount::default());
        app.add_observer(
            |_event: On<ui_widget::RequestDialogClose>, mut count: ResMut<CloseDialogCount>| {
                count.0 += 1;
            },
        );
        app.world_mut().despawn(old_save_button);

        finish_save_musiclist_success(
            app.world_mut(),
            MusiclistDetailSaveGuard {
                musiclist_id: "musiclist-a".to_string(),
                button_entity: old_save_button,
                token: 1,
            },
            true,
        );
        app.update();

        assert_eq!(
            app.world()
                .resource::<MusiclistDetailSaveState>()
                .in_flight
                .get("musiclist-a"),
            None
        );
        assert_eq!(app.world().resource::<CloseDialogCount>().0, 0);
    }

    #[test]
    fn stale_save_completion_does_not_block_or_clear_new_dialog_save() {
        let mut app = App::new();
        let old_save_button = app.world_mut().spawn_empty().id();
        app.insert_resource(MusiclistDetailSaveState::default());
        let old_guard = try_begin_save_musiclist(
            &mut app.world_mut().resource_mut::<MusiclistDetailSaveState>(),
            "musiclist-a".to_string(),
            old_save_button,
        )
        .expect("old save should begin");
        app.world_mut().despawn(old_save_button);

        let new_save_button = app.world_mut().spawn_empty().id();
        app.world_mut()
            .resource_mut::<MusiclistDetailSaveState>()
            .in_flight
            .insert(
                "musiclist-a".to_string(),
                MusiclistDetailSaveInFlight {
                    button_entity: new_save_button,
                    token: old_guard.token + 1,
                },
            );

        finish_save_musiclist_success(app.world_mut(), old_guard, true);

        assert_eq!(
            app.world()
                .resource::<MusiclistDetailSaveState>()
                .in_flight
                .get("musiclist-a"),
            Some(&MusiclistDetailSaveInFlight {
                button_entity: new_save_button,
                token: 2,
            })
        );
    }

    #[test]
    fn stale_save_failure_does_not_restore_button_or_emit_toast_when_token_mismatches() {
        let mut app = App::new();
        app.insert_resource(build_i18n("en"));
        app.insert_resource(ToastMessages::default());
        app.add_observer(|event: On<ShowToast>, mut toasts: ResMut<ToastMessages>| {
            toasts.0.push(event.message.clone());
        });
        let old_save_button = app.world_mut().spawn_empty().id();
        let new_save_button = app.world_mut().spawn(InteractionDisabled).id();
        app.insert_resource(MusiclistDetailSaveState {
            in_flight: [(
                "musiclist-a".to_string(),
                MusiclistDetailSaveInFlight {
                    button_entity: new_save_button,
                    token: 2,
                },
            )]
            .into(),
            next_token: 3,
        });
        app.world_mut().despawn(old_save_button);
        let i18n = build_i18n("en");

        finish_save_musiclist_failure(
            app.world_mut(),
            MusiclistDetailSaveGuard {
                musiclist_id: "musiclist-a".to_string(),
                button_entity: old_save_button,
                token: 1,
            },
            &i18n,
        );
        app.update();

        assert!(app.world().entity(new_save_button).contains::<InteractionDisabled>());
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 0);
        assert_eq!(
            app.world()
                .resource::<MusiclistDetailSaveState>()
                .in_flight
                .get("musiclist-a"),
            Some(&MusiclistDetailSaveInFlight {
                button_entity: new_save_button,
                token: 2,
            })
        );
    }

    #[test]
    fn stale_unfavorite_success_from_closed_dialog_does_not_close_current_dialog() {
        let mut app = App::new();
        app.insert_resource(MusiclistDetailActionState::default());
        app.insert_resource(CloseDialogCount::default());
        app.add_observer(
            |_event: On<ui_widget::RequestDialogClose>, mut count: ResMut<CloseDialogCount>| {
                count.0 += 1;
            },
        );
        let key = DetailDialogActionKey::Unfavorite {
            musiclist_id: "favorite-a".to_string(),
        };
        let old_dialog = app.world_mut().spawn_empty().id();
        let old_button = app.world_mut().spawn_empty().id();
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key.clone(),
        ));
        app.world_mut().despawn(old_button);
        app.world_mut().despawn(old_dialog);
        let _replacement_dialog = app.world_mut().spawn_empty().id();

        finish_unfavorite_musiclist_success(
            app.world_mut(),
            MusiclistDetailUnfavoriteGuard {
                dialog_entity: old_dialog,
                button_entity: old_button,
            },
            &key,
        );
        app.update();

        assert_eq!(app.world().resource::<CloseDialogCount>().0, 0);
        assert!(
            app.world()
                .resource::<MusiclistDetailActionState>()
                .in_flight
                .is_empty()
        );
    }

    #[test]
    fn unfavorite_success_closes_its_dialog_after_tab_switch_destroys_action_button() {
        let mut app = App::new();
        app.insert_resource(MusiclistDetailActionState::default());
        app.insert_resource(CloseDialogCount::default());
        app.add_observer(
            |_event: On<ui_widget::RequestDialogClose>, mut count: ResMut<CloseDialogCount>| {
                count.0 += 1;
            },
        );
        let key = DetailDialogActionKey::Unfavorite {
            musiclist_id: "favorite-a".to_string(),
        };
        let dialog = app.world_mut().spawn_empty().id();
        let button = app.world_mut().spawn_empty().id();
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key.clone(),
        ));
        app.world_mut().despawn(button);

        finish_unfavorite_musiclist_success(
            app.world_mut(),
            MusiclistDetailUnfavoriteGuard {
                dialog_entity: dialog,
                button_entity: button,
            },
            &key,
        );
        app.update();

        assert_eq!(app.world().resource::<CloseDialogCount>().0, 1);
        assert!(
            app.world()
                .resource::<MusiclistDetailActionState>()
                .in_flight
                .is_empty()
        );
    }

    #[test]
    fn detail_action_gate_rejects_duplicate_and_allows_after_completion() {
        let mut app = App::new();
        app.insert_resource(MusiclistDetailActionState::default());
        let button = app.world_mut().spawn(InteractionDisabled).id();
        let key = DetailDialogActionKey::CloneFromFavorite {
            musiclist_id: "favorite-a".to_string(),
        };

        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key.clone(),
        ));
        assert!(!try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key.clone(),
        ));

        finish_detail_action(app.world_mut(), button, &key);

        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key,
        ));
    }

    #[tokio::test]
    async fn clone_from_favorite_task_success_reports_saved_and_restores_gate() {
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let mut app = App::new();
        app.init_resource::<MusiclistDetailActionState>()
            .init_resource::<CloneNotices>()
            .add_observer(|event: On<ShowToast>, mut notices: ResMut<CloneNotices>| {
                notices
                    .0
                    .push((event.level.clone(), event.message.clone(), event.duration_ms));
            });
        let i18n = build_i18n("en");
        let button = app.world_mut().spawn(InteractionDisabled).id();
        let key = DetailDialogActionKey::CloneFromFavorite {
            musiclist_id: "favorite-a".to_string(),
        };
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key.clone(),
        ));

        let mut task = clone_from_favorite_task("favorite-a".to_string(), button, i18n.clone());
        let run = task.0.take().expect("clone task body");
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::CloneFromFavorite(reply, params) = ivk_rx.recv().await.expect("clone invoke") else {
            panic!("expected clone from favorite invoke");
        };
        assert_eq!(params.musiclist_id, "favorite-a");
        reply.send(Ok("saved-local".to_string())).expect("clone reply");

        let mut cq = invocation
            .await
            .expect("clone invocation")
            .expect("clone command queue");
        cq.apply(app.world_mut());
        app.update();

        assert_eq!(
            app.world().resource::<CloneNotices>().0,
            vec![(ToastLevel::Success, i18n.t("musiclist-clone-success"), 4000)]
        );
        assert!(!app.world().entity(button).contains::<InteractionDisabled>());
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key,
        ));
    }

    #[tokio::test]
    async fn clone_from_favorite_task_failure_reports_warning_and_restores_gate() {
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let mut app = App::new();
        app.init_resource::<MusiclistDetailActionState>()
            .init_resource::<CloneNotices>()
            .add_observer(|event: On<ShowToast>, mut notices: ResMut<CloneNotices>| {
                notices
                    .0
                    .push((event.level.clone(), event.message.clone(), event.duration_ms));
            });
        let i18n = build_i18n("en");
        let button = app.world_mut().spawn(InteractionDisabled).id();
        let key = DetailDialogActionKey::CloneFromFavorite {
            musiclist_id: "favorite-a".to_string(),
        };
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key.clone(),
        ));

        let mut task = clone_from_favorite_task("favorite-a".to_string(), button, i18n.clone());
        let run = task.0.take().expect("clone task body");
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::CloneFromFavorite(reply, params) = ivk_rx.recv().await.expect("clone invoke") else {
            panic!("expected clone from favorite invoke");
        };
        assert_eq!(params.musiclist_id, "favorite-a");
        reply
            .send(Err(anyhow::anyhow!("save failed")))
            .expect("clone failure reply");

        let mut cq = invocation
            .await
            .expect("clone invocation")
            .expect("clone command queue");
        cq.apply(app.world_mut());
        app.update();

        assert_eq!(
            app.world().resource::<CloneNotices>().0,
            vec![(ToastLevel::Warning, i18n.t("musiclist-clone-failed"), 5000)]
        );
        assert!(!app.world().entity(button).contains::<InteractionDisabled>());
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key,
        ));
    }

    fn assert_remote_clone_detail_completion(
        complete: bool,
        expected_level: ToastLevel,
        expected_message_key: &str,
        expected_duration_ms: u64,
    ) {
        let mut app = App::new();
        app.init_resource::<MusiclistDetailActionState>()
            .init_resource::<CloneNotices>()
            .add_observer(|event: On<ShowToast>, mut notices: ResMut<CloneNotices>| {
                notices
                    .0
                    .push((event.level.clone(), event.message.clone(), event.duration_ms));
            });
        let i18n = build_i18n("en");
        let button = app.world_mut().spawn(InteractionDisabled).id();
        let key = DetailDialogActionKey::RemoteClone {
            endpoint_id: "endpoint-a".to_string(),
            musiclist_id: "remote-a".to_string(),
        };
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key.clone(),
        ));

        super::apply_remote_clone_detail_completion(app.world_mut(), button, &key, &i18n, complete);
        app.update();

        assert_eq!(
            app.world().resource::<CloneNotices>().0,
            vec![(expected_level, i18n.t(expected_message_key), expected_duration_ms)]
        );
        assert!(!app.world().entity(button).contains::<InteractionDisabled>());
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key,
        ));
    }

    #[test]
    fn remote_clone_notice_detail_success_completion_finishes_once() {
        assert_remote_clone_detail_completion(true, ToastLevel::Success, "musiclist-clone-success", 4000);
    }

    #[test]
    fn remote_clone_notice_detail_error_completion_finishes_once() {
        assert_remote_clone_detail_completion(false, ToastLevel::Warning, "musiclist-clone-failed", 5000);
    }

    #[test]
    fn remote_favorite_and_clone_have_separate_duplicate_gates() {
        let mut state = MusiclistDetailActionState::default();
        let favorite_key = DetailDialogActionKey::RemoteFavorite {
            endpoint_id: "endpoint-a".to_string(),
            musiclist_id: "remote-a".to_string(),
        };
        let clone_key = DetailDialogActionKey::RemoteClone {
            endpoint_id: "endpoint-a".to_string(),
            musiclist_id: "remote-a".to_string(),
        };

        assert!(try_begin_detail_action(&mut state, favorite_key.clone()));
        assert!(!try_begin_detail_action(&mut state, favorite_key));
        assert!(try_begin_detail_action(&mut state, clone_key.clone()));
        assert!(!try_begin_detail_action(&mut state, clone_key));
    }

    #[test]
    fn musiclist_export_ui_favorited_uses_basic_sharing_favorite_and_exact_hint() {
        let mut app = dialog_test_app();
        app.insert_resource(build_i18n("zh-CN"));
        app.add_observer(on_musiclist_detail_tab_changed);
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Favorited {
                musiclist: favorited_musiclist("favorite-a", ContentSyncState::Synced, None),
            },
        );
        app.update();

        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("favorited detail tab bar");
        app.world_mut().commands().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 1,
        });
        app.update();

        let texts = texts_below::<MusiclistDetailDialogSection>(&mut app);
        assert!(texts.contains(&"仅导出文件名和音乐名，不包含音频；重新导入前需先将音乐加入曲库。".to_string()));
        assert!(texts.contains(&"导出歌单".to_string()));
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ExportMusiclistButton>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<MlShareSwitch>>()
                .iter(app.world())
                .count(),
            0
        );

        app.world_mut().commands().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 2,
        });
        app.update();
        assert!(texts_below::<MusiclistDetailDialogSection>(&mut app).contains(&"刷新".to_string()));
    }

    #[test]
    fn musiclist_export_ui_remote_detail_has_no_export_entry() {
        let mut app = dialog_test_app();
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Remote {
                endpoint_id: "remote-a".to_string(),
                display_name: "Remote".to_string(),
                remote_musiclist_id: "remote-list".to_string(),
                musiclist: MusicList {
                    id: "remote-list".to_string(),
                    ..MusicList::default()
                },
                revision_id: "revision".to_string(),
                resolved_cover_hash: String::new(),
            },
        );
        app.update();
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ExportMusiclistButton>>()
                .iter(app.world())
                .count(),
            0
        );
    }

    fn assert_detail_has_export_entry(data: DetailDialogData, sharing_index: usize) {
        let mut app = dialog_test_app();
        app.init_resource::<MusiclistDetailActionState>();
        app.add_observer(on_musiclist_detail_tab_changed);
        spawn_detail_dialog(app.world_mut(), data);
        app.update();
        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("local detail tab bar");
        app.world_mut().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: sharing_index,
        });
        app.update();
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ExportMusiclistButton>>()
                .iter(app.world())
                .count(),
            1
        );
    }

    #[test]
    fn musiclist_export_ui_all_local_collection_qualifications_have_sharing_entry() {
        for (id, source_mode) in [
            ("ordinary-local", None),
            ("imported-local", None),
            ("cloned-local", Some("Cloned".to_string())),
            ("device:Favorites", None),
        ] {
            assert_detail_has_export_entry(
                DetailDialogData::Local {
                    can_delete: false,
                    name_owner: None,
                    musiclist: MusicList {
                        id: id.to_string(),
                        kind: ListKind::Collection,
                        source_mode,
                        ..MusicList::default()
                    },
                    can_rename: id != "device:Favorites",
                },
                1,
            );
        }
        assert_detail_has_export_entry(
            DetailDialogData::Favorited {
                musiclist: favorited_musiclist("favorited-local", ContentSyncState::Synced, None),
            },
            1,
        );
    }

    #[test]
    fn musiclist_cover_picker_opens_file_browser_with_supported_extensions() {
        let mut app = App::new();
        app.init_resource::<BrowserRequests>()
            .add_observer(capture_browser_request);
        let button = app
            .world_mut()
            .spawn((
                DetailCoverSelectButton,
                cover_select_button_observer("musiclist-cover".to_string()),
            ))
            .id();

        app.world_mut().trigger(Activate { entity: button });
        app.update();

        assert_eq!(
            app.world().resource::<BrowserRequests>().0,
            vec![(
                PathBrowserPurpose::MusiclistCover {
                    musiclist_id: "musiclist-cover".to_string(),
                },
                BrowserSelectionMode::File,
                Some(vec![
                    "jpg".to_string(),
                    "jpeg".to_string(),
                    "png".to_string(),
                    "webp".to_string()
                ]),
            )]
        );
    }

    #[test]
    fn musiclist_cover_preview_limits_longest_edge_to_512() {
        let temp = tempfile::tempdir().expect("preview tempdir");
        let path = temp.path().join("large-preview.png");
        image::RgbaImage::from_pixel(1024, 256, image::Rgba([32, 96, 160, 255]))
            .save(&path)
            .expect("write preview fixture");

        let preview =
            load_musiclist_cover_preview(path.to_str().expect("utf-8 preview path")).expect("decode preview fixture");

        assert_eq!(preview.width(), 512);
        assert_eq!(preview.height(), 128);
    }

    #[test]
    fn adaptive_properties_keep_draft_when_child_picker_closes_or_delivers() {
        use crate::ui::widget::folder_browser::{CloseFolderBrowser, FolderBrowserOverlay, FolderBrowserPlugin};
        let mut app = dialog_test_app();
        app.add_plugins((
            ui_widget::DialogPlugin,
            crate::ui::popup::PopupPlugin,
            FolderBrowserPlugin,
        ))
        .init_resource::<CapturedAsyncTasks>()
        .init_resource::<crate::plugin::ui_redraw_burst::UiRedrawBurst>()
        .add_message::<bevy::window::RequestRedraw>()
        .add_observer(capture_async_task)
        .add_observer(super::on_musiclist_cover_selected);
        crate::plugin::async_task::install_deferred_tasks(&mut app);
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Original"));
        app.update();
        let parent = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
            .single(app.world())
            .unwrap();
        let name = app
            .world_mut()
            .query_filtered::<Entity, With<DetailNameInput>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<ui_widget::TextInputValue>(name).unwrap().0 = "Unsaved name".into();
        let cover = app
            .world_mut()
            .query_filtered::<Entity, With<DetailCoverSelectButton>>()
            .single(app.world())
            .unwrap();
        for deliver in [false, true] {
            app.world_mut().trigger(Activate { entity: cover });
            app.update();
            let child = app
                .world_mut()
                .query_filtered::<Entity, With<FolderBrowserOverlay>>()
                .single(app.world())
                .unwrap();
            assert!(
                app.world().get::<GlobalZIndex>(child).unwrap().0 > app.world().get::<GlobalZIndex>(parent).unwrap().0
            );
            app.insert_resource(crate::ui::viewport::ViewportSize::Compact);
            app.update();
            let browser = app
                .world()
                .get::<ui_widget::design_system::ModalParts>(child)
                .expect("shared folder browser dialog");
            assert_eq!(
                app.world().get::<ChildOf>(browser.dialog).map(ChildOf::parent),
                Some(child)
            );
            if deliver {
                // Only the typed result is substituted; both real dialogs and close paths remain in use.
                app.world_mut().trigger(BrowserSelected::File {
                    purpose: PathBrowserPurpose::MusiclistCover {
                        musiclist_id: "local-list".into(),
                    },
                    path: "/fixture/selected.png".into(),
                });
                app.world_mut().trigger(CloseFolderBrowser);
            } else {
                app.world_mut().trigger(ui_widget::RequestDialogClose { entity: child });
            }
            for _ in 0..3 {
                app.update();
            }
            assert!(app.world().get_entity(parent).is_ok());
            assert!(app.world().get_entity(child).is_err());
            assert_eq!(
                app.world().get::<ui_widget::TextInputValue>(name).unwrap().0,
                "Unsaved name"
            );
            assert_eq!(
                app.world_mut()
                    .query::<&ui_widget::DialogOverlay>()
                    .iter(app.world())
                    .count(),
                1
            );
        }
        let content = app
            .world_mut()
            .query::<&PendingMusiclistCoverPath>()
            .single(app.world())
            .unwrap();
        assert_eq!(content.0, "/fixture/selected.png");
    }

    #[test]
    fn musiclist_cover_picker_keeps_only_matching_selected_file() {
        let mut app = App::new();
        app.init_resource::<CapturedAsyncTasks>()
            .add_observer(super::on_musiclist_cover_selected)
            .add_observer(capture_async_task);
        let tab_bar = app.world_mut().spawn_empty().id();
        let content = app
            .world_mut()
            .spawn(MusiclistDetailDialogContent {
                tab_bar,
                data: local_dialog_data("Cover target"),
            })
            .id();

        app.world_mut().trigger(BrowserSelected::Directory {
            purpose: PathBrowserPurpose::MusiclistCover {
                musiclist_id: "local-list".to_string(),
            },
            path: "/tmp/wrong-directory".to_string(),
        });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::MusiclistCover {
                musiclist_id: "another-list".to_string(),
            },
            path: "/tmp/wrong-id.png".to_string(),
        });
        app.update();
        assert!(app.world().get::<PendingMusiclistCoverPath>(content).is_none());

        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::MusiclistCover {
                musiclist_id: "local-list".to_string(),
            },
            path: "/tmp/selected.png".to_string(),
        });
        app.update();
        assert_eq!(
            app.world()
                .get::<PendingMusiclistCoverPath>(content)
                .map(|path| path.0.as_str()),
            Some("/tmp/selected.png")
        );
        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
    }

    #[tokio::test]
    async fn saving_properties_preserves_newer_drafts_and_child_tasks_on_completion() {
        use crate::ui::widget::folder_browser::{CloseFolderBrowser, FolderBrowserOverlay, FolderBrowserPlugin};
        for change in ["name", "cover", "child"] {
            let mut app = dialog_test_app();
            app.add_plugins((ui_widget::DialogPlugin, FolderBrowserPlugin))
                .init_resource::<MusiclistDetailSaveState>()
                .init_resource::<MusiclistDetailActionState>()
                .init_resource::<CapturedAsyncTasks>()
                .init_resource::<crate::plugin::ui_redraw_burst::UiRedrawBurst>()
                .add_message::<bevy::window::RequestRedraw>()
                .add_observer(capture_async_task)
                .add_observer(super::on_musiclist_cover_selected)
                .add_observer(on_musiclist_detail_tab_changed);
            crate::plugin::async_task::install_deferred_tasks(&mut app);
            spawn_detail_dialog(app.world_mut(), local_dialog_data("Original"));
            app.update();
            let parent = app
                .world_mut()
                .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
                .single(app.world())
                .unwrap();
            let name = app
                .world_mut()
                .query_filtered::<Entity, With<DetailNameInput>>()
                .single(app.world())
                .unwrap();
            app.world_mut().get_mut::<ui_widget::TextInputValue>(name).unwrap().0 = "Submitted name".into();
            let i18n = app.world().resource::<crate::i18n::I18n>().clone();
            let save = button_with_label(&mut app, &i18n.t("save"));
            app.world_mut().trigger(Activate { entity: save });
            app.update();
            let mut task = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.pop().unwrap();
            let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
            let invocation = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            let Ivk::UpdateMusiclist(reply, params) = ivk_rx.recv().await.unwrap() else {
                panic!("expected actual property save");
            };
            assert_eq!(params.musiclist.name, "Submitted name");
            let child = if change == "child" {
                let cover = app
                    .world_mut()
                    .query_filtered::<Entity, With<DetailCoverSelectButton>>()
                    .single(app.world())
                    .unwrap();
                app.world_mut().trigger(Activate { entity: cover });
                app.update();
                // The browser's initial read is captured, not executed against a filesystem.
                assert_eq!(app.world().resource::<CapturedAsyncTasks>().0.len(), 1);
                app.world_mut().resource_mut::<CapturedAsyncTasks>().0.pop();
                Some(
                    app.world_mut()
                        .query_filtered::<Entity, With<FolderBrowserOverlay>>()
                        .single(app.world())
                        .unwrap(),
                )
            } else if change == "name" {
                app.world_mut().get_mut::<ui_widget::TextInputValue>(name).unwrap().0 = "New unsaved name".into();
                None
            } else {
                app.world_mut().trigger(BrowserSelected::File {
                    purpose: PathBrowserPurpose::MusiclistCover {
                        musiclist_id: "local-list".into(),
                    },
                    path: "/fixture/new-cover.png".into(),
                });
                app.update();
                // The real result observer records the draft; no filesystem preview runs here.
                assert_eq!(app.world().resource::<CapturedAsyncTasks>().0.len(), 1);
                app.world_mut().resource_mut::<CapturedAsyncTasks>().0.pop();
                None
            };
            reply.send(Ok(())).unwrap();
            let mut completion = invocation.await.unwrap().unwrap();
            completion.apply(app.world_mut());
            app.update();
            assert!(
                app.world().get_entity(parent).is_ok(),
                "completion must preserve newer draft or child task"
            );
            assert!(app.world().get::<InteractionDisabled>(save).is_none());
            if let Some(child) = child {
                assert!(app.world().get_entity(child).is_ok());
                app.world_mut().trigger(CloseFolderBrowser);
                for _ in 0..3 {
                    app.update();
                }
            } else if change == "name" {
                assert_eq!(
                    app.world().get::<ui_widget::TextInputValue>(name).unwrap().0,
                    "New unsaved name"
                );
            }
            let tab = app
                .world_mut()
                .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
                .single(app.world())
                .unwrap();
            app.world_mut().trigger(ui_widget::TabChanged {
                tab_bar_entity: tab,
                index: 1,
            });
            app.update();
            app.world_mut().trigger(ui_widget::TabChanged {
                tab_bar_entity: tab,
                index: 0,
            });
            app.update();
            let rebuilt_name = app
                .world_mut()
                .query_filtered::<&ui_widget::TextInputValue, With<DetailNameInput>>()
                .single(app.world())
                .unwrap();
            assert_eq!(
                rebuilt_name.0,
                if change == "name" {
                    "New unsaved name"
                } else {
                    "Submitted name"
                },
                "Tab rebuild must retain the current draft after save completion"
            );
            app.world_mut().trigger(ui_widget::TabChanged {
                tab_bar_entity: tab,
                index: 1,
            });
            app.update();
            // Save from Sharing, where the name inputs are absent, using the current draft.
            app.world_mut().trigger(Activate { entity: save });
            app.update();
            let mut task = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.pop().unwrap();
            let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
            let invocation = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            let Ivk::UpdateMusiclist(reply, params) = ivk_rx.recv().await.unwrap() else {
                panic!("expected subsequent property save");
            };
            assert_eq!(
                params.musiclist.name,
                if change == "name" {
                    "New unsaved name"
                } else {
                    "Submitted name"
                }
            );
            assert_eq!(
                params.cover_upload_path.as_deref(),
                (change == "cover").then_some("/fixture/new-cover.png")
            );
            let unrelated = app.world_mut().spawn(ui_widget::dialog_overlay_bundle()).id();
            reply.send(Ok(())).unwrap();
            let mut completion = invocation.await.unwrap().unwrap();
            completion.apply(app.world_mut());
            app.update();
            assert!(app.world().get_entity(parent).is_err());
            assert!(
                app.world().get_entity(unrelated).is_ok(),
                "save must not close other tasks"
            );
        }
    }

    #[tokio::test]
    async fn musiclist_cover_picker_actual_dialog_previews_then_saves_only_after_submit() {
        let mut app = dialog_test_app();
        app.add_plugins(crate::ui::view::musiclists::MusiclistsPlugin)
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<BrowserRequests>()
            .add_observer(capture_async_task)
            .add_observer(capture_browser_request);
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Cover target"));
        app.update();

        let cover_button = app
            .world_mut()
            .query_filtered::<Entity, With<DetailCoverSelectButton>>()
            .single(app.world())
            .expect("actual cover select button");
        app.world_mut().trigger(Activate { entity: cover_button });
        app.update();
        assert_eq!(
            app.world().resource::<BrowserRequests>().0,
            vec![(
                PathBrowserPurpose::MusiclistCover {
                    musiclist_id: "local-list".to_string(),
                },
                BrowserSelectionMode::File,
                Some(vec![
                    "jpg".to_string(),
                    "jpeg".to_string(),
                    "png".to_string(),
                    "webp".to_string(),
                ]),
            )]
        );

        let preview_path = lianyin_share::development_workspace_root()
            .expect("dialog tests run in the source workspace")
            .join("packaging/linux/desktop-icon-256.png")
            .to_string_lossy()
            .into_owned();
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::MusiclistCover {
                musiclist_id: "local-list".to_string(),
            },
            path: preview_path.clone(),
        });
        app.update();

        let preview_entity = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistCoverPreview>>()
            .single(app.world())
            .expect("actual dialog cover preview");
        let mut preview_task = app
            .world_mut()
            .resource_mut::<CapturedAsyncTasks>()
            .0
            .pop()
            .expect("selection should create one local preview task");
        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
        let run_preview = preview_task.0.take().expect("preview task body");
        let (preview_ivk_tx, mut preview_ivk_rx) = tokio::sync::mpsc::channel(1);
        let mut preview_cq = run_preview(InvokeSender { ivk_tx: preview_ivk_tx })
            .await
            .expect("preview command queue");
        assert!(preview_ivk_rx.try_recv().is_err(), "preview must not invoke backend");
        preview_cq.apply(app.world_mut());

        let preview_handle = app
            .world()
            .get::<ImageNode>(preview_entity)
            .expect("preview image node")
            .image
            .clone();
        let preview_image = app
            .world()
            .resource::<Assets<Image>>()
            .get(&preview_handle)
            .expect("decoded preview image");
        assert_eq!(preview_image.width(), 256);
        assert_eq!(preview_image.height(), 256);

        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("actual dialog tab bar");
        app.world_mut().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 1,
        });
        app.update();
        app.world_mut().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 0,
        });
        app.update();
        let rebuilt_preview = app
            .world_mut()
            .query_filtered::<&ImageNode, With<MusiclistCoverPreview>>()
            .single(app.world())
            .expect("rebuilt dialog cover preview");
        assert!(
            app.world()
                .resource::<Assets<Image>>()
                .get(&rebuilt_preview.image)
                .is_some(),
            "selected preview should survive switching tabs"
        );

        let footer = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::DialogFooter>>()
            .single(app.world())
            .expect("dialog footer");
        let mut descendants = Vec::new();
        collect_descendants(app.world(), footer, &mut descendants);
        let save = descendants
            .into_iter()
            .find(|entity| {
                app.world()
                    .get::<bevy_flair::prelude::ClassList>(*entity)
                    .is_some_and(|classes| {
                        classes.contains("button") && !classes.contains("soft") && !classes.contains("ghost")
                    })
            })
            .expect("actual save button");
        app.world_mut().trigger(Activate { entity: save });
        app.update();

        let mut task = app
            .world_mut()
            .resource_mut::<CapturedAsyncTasks>()
            .0
            .pop()
            .expect("save should create one async task");
        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
        let run = task.0.take().expect("actual save task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("update musiclist invoke") {
                Ivk::UpdateMusiclist(reply, params) => {
                    assert_eq!(params.musiclist.id, "local-list");
                    assert_eq!(params.cover_upload_path.as_deref(), Some(preview_path.as_str()));
                    reply.send(Ok(())).expect("reply update result");
                }
                _ => panic!("expected update musiclist invoke"),
            }
        });

        let _ = run(InvokeSender { ivk_tx }).await.expect("actual save command queue");
        responder.await.expect("update responder");
    }

    #[tokio::test]
    async fn musiclist_detail_save_sends_selected_cover_path() {
        let guard = MusiclistDetailSaveGuard {
            musiclist_id: "musiclist-cover".to_string(),
            button_entity: Entity::from_bits(41),
            token: 1,
        };
        let mut task = save_musiclist_task(
            MusicList {
                id: "musiclist-cover".to_string(),
                ..MusicList::default()
            },
            Some("/tmp/selected.png".to_string()),
            guard,
            build_i18n("en"),
        );
        let run = task.0.take().expect("save task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("update musiclist invoke") {
                Ivk::UpdateMusiclist(reply, params) => {
                    assert_eq!(params.musiclist.id, "musiclist-cover");
                    assert_eq!(params.cover_upload_path.as_deref(), Some("/tmp/selected.png"));
                    reply.send(Ok(())).expect("reply update result");
                }
                _ => panic!("expected update musiclist invoke"),
            }
        });

        let _ = run(InvokeSender { ivk_tx }).await.expect("save command queue");
        responder.await.expect("update responder");

        let mut task = save_musiclist_task(
            MusicList {
                id: "musiclist-without-cover".to_string(),
                ..MusicList::default()
            },
            None,
            MusiclistDetailSaveGuard {
                musiclist_id: "musiclist-without-cover".to_string(),
                button_entity: Entity::from_bits(42),
                token: 2,
            },
            build_i18n("en"),
        );
        let run = task.0.take().expect("save task body without cover");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("update musiclist invoke") {
                Ivk::UpdateMusiclist(reply, params) => {
                    assert_eq!(params.musiclist.id, "musiclist-without-cover");
                    assert_eq!(params.cover_upload_path, None);
                    reply.send(Ok(())).expect("reply update result");
                }
                _ => panic!("expected update musiclist invoke"),
            }
        });

        let _ = run(InvokeSender { ivk_tx })
            .await
            .expect("save command queue without cover");
        responder.await.expect("update responder");
    }

    #[tokio::test]
    async fn musiclist_export_ui_desktop_click_selection_and_completion_use_actual_observers() {
        let mut app = dialog_test_app();
        app.init_resource::<MusiclistDetailActionState>()
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<BrowserRequests>()
            .init_resource::<ToastMessages>()
            .add_observer(on_musiclist_detail_tab_changed)
            .add_observer(super::on_export_directory_selected)
            .add_observer(capture_async_task)
            .add_observer(capture_browser_request)
            .add_observer(|event: On<ShowToast>, mut toasts: ResMut<ToastMessages>| {
                toasts.0.push(event.message.clone());
            });
        spawn_detail_dialog(
            app.world_mut(),
            DetailDialogData::Local {
                can_delete: false,
                name_owner: None,
                musiclist: MusicList {
                    id: "musiclist-desktop".to_string(),
                    kind: ListKind::Collection,
                    ..MusicList::default()
                },
                can_rename: true,
            },
        );
        app.update();
        let tab_bar = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .expect("detail tab bar");
        app.world_mut().trigger(ui_widget::TabChanged {
            tab_bar_entity: tab_bar,
            index: 1,
        });
        app.update();
        let button = app
            .world_mut()
            .query_filtered::<Entity, With<ExportMusiclistButton>>()
            .single(app.world())
            .expect("export button");

        app.world_mut().trigger(Activate { entity: button });
        app.update();
        assert_eq!(
            app.world().resource::<BrowserRequests>().0,
            vec![(
                PathBrowserPurpose::ExportMusiclist {
                    musiclist_id: "musiclist-desktop".to_string(),
                },
                BrowserSelectionMode::Directory,
                None,
            )]
        );
        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
        assert!(app.world().resource::<ToastMessages>().0.is_empty());

        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ExportMusiclist {
                musiclist_id: "musiclist-desktop".to_string(),
            },
            path: "C:/wrong/list.m3u8".to_string(),
        });
        app.world_mut().trigger(BrowserSelected::Directory {
            purpose: PathBrowserPurpose::AddLibrary,
            path: "C:/wrong".to_string(),
        });
        app.update();
        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());

        app.world_mut().trigger(BrowserSelected::Directory {
            purpose: PathBrowserPurpose::ExportMusiclist {
                musiclist_id: "musiclist-desktop".to_string(),
            },
            path: "C:/chosen".to_string(),
        });
        app.update();
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedAsyncTasks>()
            .0
            .pop()
            .expect("matching directory should start export task");
        let run = task.0.take().expect("export task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("export invoke") {
                Ivk::ExportMusiclistM3u8(reply, params) => {
                    assert_eq!(params.musiclist_id, "musiclist-desktop");
                    assert_eq!(params.destination_directory.as_deref(), Some("C:/chosen"));
                    reply
                        .send(Ok(ExportMusiclistM3u8Return::Success(ExportMusiclistM3u8Result {
                            output_path: "C:/chosen/list.m3u8".to_string(),
                            total_entries: 1,
                            written_entries: 1,
                            filename_entries: 1,
                            title_fallback_entries: 0,
                            excluded_entries: 0,
                        })))
                        .expect("reply export result");
                }
                _ => panic!("expected export invoke"),
            }
        });
        let mut cq = run(InvokeSender { ivk_tx }).await.expect("export command queue");
        responder.await.expect("export responder");
        cq.apply(app.world_mut());
        app.update();
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 1);
    }

    #[tokio::test]
    async fn musiclist_export_ui_android_seam_click_invokes_none_without_browser() {
        let mut app = App::new();
        app.init_resource::<MusiclistDetailActionState>()
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<BrowserRequests>()
            .add_observer(capture_async_task)
            .add_observer(capture_browser_request);
        let button = app
            .world_mut()
            .spawn(export_button_observer(
                "musiclist-android".to_string(),
                build_i18n("en"),
                true,
            ))
            .id();
        app.world_mut().trigger(Activate { entity: button });
        app.update();
        assert!(app.world().resource::<BrowserRequests>().0.is_empty());
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedAsyncTasks>()
            .0
            .pop()
            .expect("android click should start export task");
        let run = task.0.take().expect("export task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("export invoke") {
                Ivk::ExportMusiclistM3u8(reply, params) => {
                    assert_eq!(params.musiclist_id, "musiclist-android");
                    assert_eq!(params.destination_directory, None);
                    reply
                        .send(Ok(ExportMusiclistM3u8Return::Failure(
                            ExportMusiclistM3u8ErrorKind::DestinationUnavailable,
                        )))
                        .expect("reply export result");
                }
                _ => panic!("expected export invoke"),
            }
        });
        let _cq = run(InvokeSender { ivk_tx }).await.expect("export command queue");
        responder.await.expect("export responder");
    }

    #[test]
    fn musiclist_export_ui_platform_click_contract_uses_none_on_android_and_browser_elsewhere() {
        assert_eq!(
            export_click_action(true),
            ExportClickAction::Invoke {
                destination_directory: None
            }
        );
        assert_eq!(export_click_action(false), ExportClickAction::Browse);
    }

    #[test]
    fn musiclist_export_ui_action_keys_deduplicate_per_musiclist_id() {
        let mut state = MusiclistDetailActionState::default();
        let first = DetailDialogActionKey::Export {
            musiclist_id: "musiclist-a".to_string(),
        };
        let second = DetailDialogActionKey::Export {
            musiclist_id: "musiclist-b".to_string(),
        };
        assert!(try_begin_detail_action(&mut state, first.clone()));
        assert!(!try_begin_detail_action(&mut state, first));
        assert!(try_begin_detail_action(&mut state, second));
    }

    fn assert_musiclist_export_ui_completion(result: anyhow::Result<ExportMusiclistM3u8Return>) -> Vec<String> {
        let mut app = App::new();
        app.insert_resource(MusiclistDetailActionState::default());
        app.insert_resource(ToastMessages::default());
        app.add_observer(|event: On<ShowToast>, mut toasts: ResMut<ToastMessages>| {
            toasts.0.push(event.message.clone());
        });
        let key = DetailDialogActionKey::Export {
            musiclist_id: "musiclist-a".to_string(),
        };
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key.clone(),
        ));
        let i18n = build_i18n("en");
        apply_export_completion(app.world_mut(), &key, &i18n, result);
        app.update();
        assert!(
            app.world()
                .resource::<MusiclistDetailActionState>()
                .in_flight
                .is_empty()
        );
        app.world().resource::<ToastMessages>().0.clone()
    }

    #[test]
    fn musiclist_export_ui_success_emits_one_message() {
        let messages =
            assert_musiclist_export_ui_completion(Ok(ExportMusiclistM3u8Return::Success(ExportMusiclistM3u8Result {
                output_path: "C:/export/list.m3u8".to_string(),
                total_entries: 1,
                written_entries: 1,
                filename_entries: 1,
                title_fallback_entries: 0,
                excluded_entries: 0,
            })));
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("C:/export/list.m3u8"));
    }

    #[test]
    fn musiclist_export_ui_partial_success_emits_one_message() {
        let messages =
            assert_musiclist_export_ui_completion(Ok(ExportMusiclistM3u8Return::Success(ExportMusiclistM3u8Result {
                output_path: "C:/export/list.m3u8".to_string(),
                total_entries: 2,
                written_entries: 1,
                filename_entries: 1,
                title_fallback_entries: 0,
                excluded_entries: 1,
            })));
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains('1'));
    }

    #[test]
    fn musiclist_export_ui_business_failure_emits_one_message() {
        let messages = assert_musiclist_export_ui_completion(Ok(ExportMusiclistM3u8Return::Failure(
            ExportMusiclistM3u8ErrorKind::DestinationUnavailable,
        )));
        assert_eq!(messages.len(), 1);
    }

    #[test]
    fn musiclist_export_ui_outer_error_emits_one_generic_message() {
        let messages = assert_musiclist_export_ui_completion(Err(anyhow::anyhow!("sensitive path")));
        let i18n = build_i18n("en");
        assert_eq!(messages, vec![i18n.t("musiclist-export-failed")]);
    }

    #[test]
    fn musiclist_export_ui_completion_and_late_result_only_finish_matching_key() {
        let mut app = App::new();
        app.init_resource::<MusiclistDetailActionState>()
            .init_resource::<ToastMessages>()
            .add_observer(|event: On<ShowToast>, mut toasts: ResMut<ToastMessages>| {
                toasts.0.push(event.message.clone());
            });
        let key_a = DetailDialogActionKey::Export {
            musiclist_id: "musiclist-a".to_string(),
        };
        let key_b = DetailDialogActionKey::Export {
            musiclist_id: "musiclist-b".to_string(),
        };
        let unmatched = DetailDialogActionKey::Export {
            musiclist_id: "musiclist-c".to_string(),
        };
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key_a.clone(),
        ));
        assert!(try_begin_detail_action(
            &mut app.world_mut().resource_mut::<MusiclistDetailActionState>(),
            key_b.clone(),
        ));
        let i18n = build_i18n("en");

        apply_export_completion(
            app.world_mut(),
            &unmatched,
            &i18n,
            Ok(ExportMusiclistM3u8Return::Failure(
                ExportMusiclistM3u8ErrorKind::FileCommitFailed,
            )),
        );
        app.update();
        assert!(app.world().resource::<ToastMessages>().0.is_empty());
        assert!(
            app.world()
                .resource::<MusiclistDetailActionState>()
                .in_flight
                .contains(&key_a)
        );
        assert!(
            app.world()
                .resource::<MusiclistDetailActionState>()
                .in_flight
                .contains(&key_b)
        );

        apply_export_completion(
            app.world_mut(),
            &key_a,
            &i18n,
            Ok(ExportMusiclistM3u8Return::Failure(
                ExportMusiclistM3u8ErrorKind::FileCommitFailed,
            )),
        );
        app.update();
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 1);
        assert!(
            app.world()
                .resource::<MusiclistDetailActionState>()
                .in_flight
                .contains(&key_b)
        );

        apply_export_completion(
            app.world_mut(),
            &key_a,
            &i18n,
            Err(anyhow::anyhow!("late sensitive result")),
        );
        app.update();
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 1);
        assert!(
            app.world()
                .resource::<MusiclistDetailActionState>()
                .in_flight
                .contains(&key_b)
        );
    }
    // T2: production dialog/tab retention, sharing submission and completion.
    // Backend replies are the only substitute; draft and controls remain real.
    #[tokio::test]
    async fn committed_sharing_survives_tab_switch_and_preserves_unsaved_fields() {
        use bevy::{ui::Checked, ui_widgets::ValueChange};
        let mut app = dialog_test_app();
        app.init_resource::<CapturedAsyncTasks>()
            .init_resource::<ToastMessages>()
            .add_observer(capture_async_task)
            .add_observer(super::on_ml_share_toggle)
            .add_observer(on_musiclist_detail_tab_changed)
            .add_observer(|event: On<ShowToast>, mut toasts: ResMut<ToastMessages>| {
                toasts.0.push(event.message.clone())
            });
        spawn_detail_dialog(app.world_mut(), local_dialog_data("Original"));
        app.update();
        let input = app
            .world_mut()
            .query_filtered::<Entity, With<DetailNameInput>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<ui_widget::TextInputValue>(input).unwrap().0 = "Unsaved edit".into();
        let tabs = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistDetailDialogTabBar>>()
            .single(app.world())
            .unwrap();
        let tab = |app: &mut App, index| {
            app.world_mut().trigger(ui_widget::TabChanged {
                tab_bar_entity: tabs,
                index,
            });
            app.update();
        };
        let switch = |app: &mut App| {
            app.world_mut()
                .query_filtered::<Entity, With<MlShareSwitch>>()
                .single(app.world())
                .unwrap()
        };
        tab(&mut app, 1);
        let first = switch(&mut app);
        app.world_mut().trigger(ValueChange {
            source: first,
            value: true,
            is_final: true,
        });
        app.world_mut().flush();
        assert!(app.world().get::<InteractionDisabled>(first).is_some());
        let mut save = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.remove(0);
        // The user changes sections before the save result arrives.
        tab(&mut app, 0);
        assert!(!ui_widget::focus::is_displayed(app.world(), first));
        tab(&mut app, 1);
        assert_eq!(first, switch(&mut app));
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(save.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::UpdateMusiclistShared(reply, params) = rx.recv().await.unwrap() else {
            panic!("sharing invoke")
        };
        assert_eq!(params.musiclist_id, "local-list");
        assert!(params.shared);
        reply.send(Ok(())).unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.update();
        assert!(
            app.world().get::<Checked>(first).is_some(),
            "completion reaches the current section"
        );
        tab(&mut app, 0);
        let input = app
            .world_mut()
            .query_filtered::<Entity, With<DetailNameInput>>()
            .single(app.world())
            .unwrap();
        assert_eq!(
            app.world().get::<ui_widget::TextInputValue>(input).unwrap().0,
            "Unsaved edit"
        );
        tab(&mut app, 1);
        let current = switch(&mut app);
        assert!(
            app.world().get::<Checked>(current).is_some(),
            "returning uses the committed draft state"
        );
        app.world_mut().trigger(ValueChange {
            source: current,
            value: false,
            is_final: true,
        });
        app.world_mut().flush();
        let mut save = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.remove(0);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(save.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::UpdateMusiclistShared(reply, params) = rx.recv().await.unwrap() else {
            panic!("sharing invoke")
        };
        assert!(!params.shared);
        reply.send(Err(anyhow::anyhow!("fixture write failed"))).unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.update();
        assert!(app.world().get::<Checked>(current).is_some());
        assert!(app.world().get::<InteractionDisabled>(current).is_none());
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 1);
        tab(&mut app, 0);
        tab(&mut app, 1);
        let current = switch(&mut app);
        assert!(app.world().get::<Checked>(current).is_some());
    }
}
