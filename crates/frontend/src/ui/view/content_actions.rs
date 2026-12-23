use bevy::prelude::*;
use lianyin_share::structs::filesystem::{BrowserFilter, BrowserSelectionMode};

use crate::ui::widget::folder_browser::{BrowserSelected, CloseFolderBrowser, OpenPathBrowser, PathBrowserPurpose};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContentActionState {
    Selecting,
    SelectingFolder { network_mount: bool },
    Processing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContentActionOrigin {
    /// Identifies the initiating control and the business attempt.
    pub owner: Entity,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveContentAction {
    origin: ContentActionOrigin,
    state: ContentActionState,
}

#[derive(Resource, Default)]
struct ContentActionCoordinator {
    next_generation: u64,
    add_library: Option<ActiveContentAction>,
    musiclist_import: Option<ActiveContentAction>,
}

#[derive(Event, Clone, Copy)]
pub(crate) struct RequestAddLibrary {
    pub owner: Entity,
    pub network_mount: bool,
}

#[cfg(target_os = "ios")]
#[derive(Event)]
pub(crate) struct RequestImportAudio {
    pub owner: Entity,
}

#[derive(Event)]
pub(crate) struct RequestMusiclistImport {
    pub owner: Entity,
}

#[derive(Event)]
pub(crate) struct AddLibraryPathSelected {
    pub network_mount: bool,
    pub origin: ContentActionOrigin,
    pub path: String,
}

#[derive(Event)]
pub(crate) struct MusiclistImportPathSelected {
    pub origin: ContentActionOrigin,
    pub path: String,
}

#[derive(Event)]
pub(crate) struct MusiclistImportDirectorySelected {
    pub origin: ContentActionOrigin,
    pub path: String,
}

#[derive(Event)]
pub(crate) struct AddLibraryActionSucceeded(pub ContentActionOrigin);

#[derive(Event)]
pub(crate) struct ReportAddLibraryActionSucceeded(pub ContentActionOrigin);

#[derive(Event)]
pub(crate) struct MusiclistImportActionSucceeded(pub ContentActionOrigin);

#[derive(Event)]
pub(crate) struct ReportAddLibraryActionFailed(pub ContentActionOrigin);

#[derive(Event)]
pub(crate) struct ReportMusiclistImportActionSucceeded(pub ContentActionOrigin);

#[derive(Event)]
pub(crate) struct ReportMusiclistImportActionFailed(pub ContentActionOrigin);

#[derive(Event)]
pub(crate) struct MusiclistImportOwnerDestroyed(pub ContentActionOrigin);

pub(crate) struct ContentActionsPlugin;

impl Plugin for ContentActionsPlugin {
    fn build(&self, app: &mut App) {
        #[cfg(target_os = "ios")]
        app.add_observer(on_request_import_audio);
        app.init_resource::<ContentActionCoordinator>()
            .add_observer(on_request_add_library)
            .add_observer(on_request_musiclist_import)
            .add_observer(on_browser_selected)
            .add_observer(on_browser_closed)
            .add_observer(on_add_library_succeeded)
            .add_observer(on_add_library_failed)
            .add_observer(on_musiclist_import_succeeded)
            .add_observer(on_musiclist_import_failed)
            .add_systems(Update, clear_action_for_destroyed_owner);
    }
}

fn begin_action(coordinator: &mut ContentActionCoordinator, owner: Entity) -> Option<ContentActionOrigin> {
    if coordinator.add_library.is_some() || coordinator.musiclist_import.is_some() {
        return None;
    }
    coordinator.next_generation = coordinator.next_generation.wrapping_add(1);
    let origin = ContentActionOrigin {
        owner,
        generation: coordinator.next_generation,
    };
    Some(origin)
}

#[cfg(target_os = "android")]
pub(super) const LIBRARY_STORAGE_REQUEST: &str = "storage:library:0";

#[cfg(target_os = "android")]
#[derive(Resource)]
pub(super) struct PendingLibraryPermission(pub(super) RequestAddLibrary);

fn on_request_add_library(
    ev: On<RequestAddLibrary>,
    mut commands: Commands,
    owners: Query<Entity>,
    mut coordinator: ResMut<ContentActionCoordinator>,
    #[cfg(target_os = "android")] pending_permission: Option<Res<PendingLibraryPermission>>,
    #[cfg(target_os = "android")] setup: Res<super::setup::state::SetupWizardState>,
) {
    #[cfg(target_os = "android")]
    if owners.contains(ev.owner) && lianyin_device_name::query_android_setup_permission_status("storage") == Ok(1) {
        if pending_permission.is_none()
            && super::setup::request_android_setup_permission(
                LIBRARY_STORAGE_REQUEST,
                setup.android_permissions.activity_generation,
            )
            .is_ok()
        {
            commands.insert_resource(PendingLibraryPermission(*ev.event()));
        }
        return;
    }
    let Some(origin) = owners
        .contains(ev.owner)
        .then(|| begin_action(&mut coordinator, ev.owner))
        .flatten()
    else {
        return;
    };
    coordinator.add_library = Some(ActiveContentAction {
        origin,
        state: ContentActionState::SelectingFolder {
            network_mount: ev.network_mount,
        },
    });
    commands.trigger(OpenPathBrowser {
        purpose: PathBrowserPurpose::AddLibrary,
        mode: BrowserSelectionMode::Directory,
        filter: None,
    });
}

#[cfg(target_os = "ios")]
fn on_request_import_audio(
    ev: On<RequestImportAudio>,
    mut commands: Commands,
    owners: Query<Entity>,
    windows: Query<&bevy::window::RawHandleWrapper, With<bevy::window::PrimaryWindow>>,
    mut coordinator: ResMut<ContentActionCoordinator>,
    i18n: Res<crate::i18n::I18n>,
) {
    let Ok(window) = windows.single() else {
        commands.trigger(ui_widget::ShowToast::warning(i18n.t("ios-import-failed")));
        return;
    };
    let Some(origin) = owners
        .contains(ev.owner)
        .then(|| begin_action(&mut coordinator, ev.owner))
        .flatten()
    else {
        return;
    };
    coordinator.add_library = Some(ActiveContentAction {
        origin,
        state: ContentActionState::Processing,
    });
    commands.trigger(super::library::ios_import::import_audio_task(origin, window.clone()));
}

fn on_request_musiclist_import(
    ev: On<RequestMusiclistImport>,
    mut commands: Commands,
    owners: Query<Entity>,
    mut coordinator: ResMut<ContentActionCoordinator>,
) {
    let Some(origin) = owners
        .contains(ev.owner)
        .then(|| begin_action(&mut coordinator, ev.owner))
        .flatten()
    else {
        return;
    };
    coordinator.musiclist_import = Some(ActiveContentAction {
        origin,
        state: ContentActionState::Selecting,
    });
    commands.trigger(OpenPathBrowser {
        purpose: PathBrowserPurpose::ImportMusiclist,
        mode: BrowserSelectionMode::File,
        filter: Some(BrowserFilter {
            allowed_extensions: vec!["m3u".to_string(), "m3u8".to_string()],
        }),
    });
}

fn on_browser_selected(
    ev: On<BrowserSelected>,
    mut commands: Commands,
    mut coordinator: ResMut<ContentActionCoordinator>,
) {
    match ev.event() {
        BrowserSelected::Directory {
            purpose: PathBrowserPurpose::AddLibrary,
            path,
        } => {
            let Some(active) = coordinator.add_library.as_mut() else {
                return;
            };
            let ContentActionState::SelectingFolder { network_mount } = active.state else {
                return;
            };
            active.state = ContentActionState::Processing;
            commands.trigger(AddLibraryPathSelected {
                network_mount,
                origin: active.origin,
                path: path.clone(),
            });
        }
        BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path,
        } => {
            let Some(active) = coordinator.musiclist_import.as_mut() else {
                return;
            };
            if active.state != ContentActionState::Selecting {
                return;
            }
            active.state = ContentActionState::Processing;
            commands.trigger(MusiclistImportPathSelected {
                origin: active.origin,
                path: path.clone(),
            });
        }
        BrowserSelected::Directory {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path,
        } => {
            let Some(active) = coordinator.musiclist_import.as_mut() else {
                return;
            };
            if active.state != ContentActionState::Selecting {
                return;
            }
            active.state = ContentActionState::Processing;
            commands.trigger(MusiclistImportDirectorySelected {
                origin: active.origin,
                path: path.clone(),
            });
        }
        _ => {}
    }
}

fn on_browser_closed(_ev: On<CloseFolderBrowser>, mut coordinator: ResMut<ContentActionCoordinator>) {
    if coordinator
        .add_library
        .is_some_and(|active| matches!(active.state, ContentActionState::SelectingFolder { .. }))
    {
        coordinator.add_library = None;
    } else if coordinator
        .musiclist_import
        .is_some_and(|active| active.state == ContentActionState::Selecting)
    {
        coordinator.musiclist_import = None;
    }
}

fn finish_action(active: &mut Option<ActiveContentAction>, origin: ContentActionOrigin) -> bool {
    if active.is_some_and(|active| active.origin == origin) {
        *active = None;
        true
    } else {
        false
    }
}

fn on_add_library_succeeded(
    ev: On<ReportAddLibraryActionSucceeded>,
    mut commands: Commands,
    mut state: ResMut<ContentActionCoordinator>,
) {
    if finish_action(&mut state.add_library, ev.0) {
        commands.trigger(AddLibraryActionSucceeded(ev.0));
    }
}

fn on_add_library_failed(ev: On<ReportAddLibraryActionFailed>, mut state: ResMut<ContentActionCoordinator>) {
    finish_action(&mut state.add_library, ev.0);
}

fn on_musiclist_import_succeeded(
    ev: On<ReportMusiclistImportActionSucceeded>,
    mut commands: Commands,
    mut state: ResMut<ContentActionCoordinator>,
) {
    if finish_action(&mut state.musiclist_import, ev.0) {
        commands.trigger(MusiclistImportActionSucceeded(ev.0));
    }
}

fn on_musiclist_import_failed(ev: On<ReportMusiclistImportActionFailed>, mut state: ResMut<ContentActionCoordinator>) {
    finish_action(&mut state.musiclist_import, ev.0);
}

fn clear_action_for_destroyed_owner(
    owners: Query<()>,
    mut coordinator: ResMut<ContentActionCoordinator>,
    import: Option<Res<super::musiclists::MusiclistImportState>>,
    mut commands: Commands,
) {
    // A submitted add is application work. Uncommitted selection/import drafts
    // still use the existing source-loss cleanup; confirm tasks own committed imports.
    let lost_source = |active: &ActiveContentAction| !owners.contains(active.origin.owner);
    if coordinator.add_library.is_some_and(|active| {
        lost_source(&active) && matches!(active.state, ContentActionState::SelectingFolder { .. })
    }) {
        coordinator.add_library = None;
        commands.trigger(CloseFolderBrowser);
    } else if let Some(active) = coordinator.musiclist_import.filter(|active| {
        lost_source(active)
            && !import
                .as_ref()
                .is_some_and(|state| state.owns_completion(active.origin))
    }) {
        coordinator.musiclist_import = None;
        if active.state == ContentActionState::Selecting {
            commands.trigger(CloseFolderBrowser);
        } else {
            commands.trigger(MusiclistImportOwnerDestroyed(active.origin));
        }
    }
}

pub(crate) fn musiclist_import_origin_is_current(world: &World, origin: ContentActionOrigin) -> bool {
    world
        .get_resource::<ContentActionCoordinator>()
        .and_then(|state| state.musiclist_import)
        .is_some_and(|active| {
            active.origin == origin
                && active.state == ContentActionState::Processing
                && (world.entities().contains(origin.owner)
                    || world
                        .get_resource::<super::musiclists::MusiclistImportState>()
                        .is_some_and(|state| state.owns_completion(origin)))
        })
}

pub(crate) fn selecting_library_folder(world: &World) -> Option<RequestAddLibrary> {
    let active = world.get_resource::<ContentActionCoordinator>()?.add_library?;
    let ContentActionState::SelectingFolder { network_mount } = active.state else {
        return None;
    };
    Some(RequestAddLibrary {
        owner: active.origin.owner,
        network_mount,
    })
}

pub(crate) fn add_library_origin_is_current(world: &World, origin: ContentActionOrigin) -> bool {
    world
        .get_resource::<ContentActionCoordinator>()
        .and_then(|state| state.add_library)
        .is_some_and(|active| active.origin == origin && active.state == ContentActionState::Processing)
}

#[cfg(test)]
mod tests {
    use bevy::prelude::*;

    use super::{
        AddLibraryActionSucceeded, AddLibraryPathSelected, ContentActionOrigin, ContentActionsPlugin,
        MusiclistImportActionSucceeded, MusiclistImportOwnerDestroyed, MusiclistImportPathSelected,
        ReportAddLibraryActionFailed, ReportAddLibraryActionSucceeded, ReportMusiclistImportActionFailed,
        ReportMusiclistImportActionSucceeded, RequestAddLibrary, RequestMusiclistImport,
        musiclist_import_origin_is_current,
    };
    use crate::ui::widget::folder_browser::{BrowserSelected, CloseFolderBrowser, OpenPathBrowser, PathBrowserPurpose};

    #[derive(Resource, Default)]
    struct OpenCount(usize);

    #[derive(Resource, Default)]
    struct AddSelections(Vec<ContentActionOrigin>);

    #[derive(Resource, Default)]
    struct ImportSelections(Vec<ContentActionOrigin>);

    #[derive(Resource, Default)]
    struct DestroyedImports(Vec<ContentActionOrigin>);

    #[derive(Resource, Default)]
    struct AcceptedAddSuccesses(usize);

    #[derive(Resource, Default)]
    struct AcceptedImportSuccesses(usize);

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(ContentActionsPlugin)
            .init_resource::<OpenCount>()
            .init_resource::<AddSelections>()
            .init_resource::<ImportSelections>()
            .init_resource::<DestroyedImports>()
            .init_resource::<AcceptedAddSuccesses>()
            .init_resource::<AcceptedImportSuccesses>()
            .add_observer(|_: On<OpenPathBrowser>, mut count: ResMut<OpenCount>| count.0 += 1)
            .add_observer(|ev: On<AddLibraryPathSelected>, mut selected: ResMut<AddSelections>| {
                selected.0.push(ev.origin);
            })
            .add_observer(
                |ev: On<MusiclistImportPathSelected>, mut selected: ResMut<ImportSelections>| {
                    selected.0.push(ev.origin);
                },
            )
            .add_observer(
                |ev: On<MusiclistImportOwnerDestroyed>, mut destroyed: ResMut<DestroyedImports>| {
                    destroyed.0.push(ev.0);
                },
            )
            .add_observer(
                |_: On<AddLibraryActionSucceeded>, mut count: ResMut<AcceptedAddSuccesses>| {
                    count.0 += 1;
                },
            )
            .add_observer(
                |_: On<MusiclistImportActionSucceeded>, mut count: ResMut<AcceptedImportSuccesses>| {
                    count.0 += 1;
                },
            );
        app.update();
        app
    }

    #[test]
    fn content_action_coordinator_rejects_replacement_until_cancelled() {
        let mut app = app();
        let first = app.world_mut().spawn(Name::new("first-owner")).id();
        let second = app.world_mut().spawn(Name::new("second-owner")).id();
        app.world_mut().trigger(RequestAddLibrary {
            owner: first,
            network_mount: false,
        });
        app.world_mut().trigger(RequestAddLibrary {
            owner: first,
            network_mount: false,
        });
        app.world_mut().trigger(RequestMusiclistImport { owner: second });
        app.update();
        assert_eq!(app.world().resource::<OpenCount>().0, 1);
        app.world_mut().trigger(CloseFolderBrowser);
        app.world_mut().trigger(RequestMusiclistImport { owner: second });
        app.update();
        assert_eq!(app.world().resource::<OpenCount>().0, 2);
    }

    #[test]
    fn content_action_coordinator_ignores_stale_failure_and_clears_matching_failure() {
        let mut app = app();
        let first = app.world_mut().spawn_empty().id();
        let second = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestAddLibrary {
            owner: first,
            network_mount: false,
        });
        app.world_mut().trigger(BrowserSelected::Directory {
            purpose: PathBrowserPurpose::AddLibrary,
            path: "synthetic-library".to_string(),
        });
        app.update();
        let origin = app.world().resource::<AddSelections>().0[0];

        app.world_mut()
            .trigger(ReportAddLibraryActionFailed(ContentActionOrigin {
                owner: first,
                generation: origin.generation.wrapping_add(1),
            }));
        app.world_mut().trigger(RequestMusiclistImport { owner: second });
        app.update();
        assert_eq!(app.world().resource::<OpenCount>().0, 1);

        app.world_mut().trigger(ReportAddLibraryActionFailed(origin));
        app.world_mut().trigger(RequestMusiclistImport { owner: second });
        app.update();
        assert_eq!(app.world().resource::<OpenCount>().0, 2);
    }

    #[test]
    fn content_action_coordinator_rejects_despawned_owner() {
        let mut app = app();
        let owner = app.world_mut().spawn(Name::new("destroyed-owner")).id();
        app.world_mut().entity_mut(owner).despawn();
        app.world_mut().trigger(RequestAddLibrary {
            owner,
            network_mount: false,
        });
        assert_eq!(app.world().resource::<OpenCount>().0, 0);
    }

    #[test]
    fn content_action_coordinator_selection_close_and_terminal_finish_once() {
        let mut app = app();
        let first = app.world_mut().spawn(Name::new("first-owner")).id();
        let second = app.world_mut().spawn(Name::new("second-owner")).id();
        app.world_mut().trigger(RequestAddLibrary {
            owner: first,
            network_mount: false,
        });
        app.world_mut().trigger(BrowserSelected::Directory {
            purpose: PathBrowserPurpose::AddLibrary,
            path: "synthetic-library".to_string(),
        });
        app.update();
        let origin = app.world().resource::<AddSelections>().0[0];

        app.world_mut().trigger(CloseFolderBrowser);
        app.world_mut().trigger(RequestMusiclistImport { owner: second });
        app.update();
        assert_eq!(app.world().resource::<OpenCount>().0, 1);

        app.world_mut().trigger(ReportAddLibraryActionSucceeded(origin));
        app.world_mut().trigger(ReportAddLibraryActionSucceeded(origin));
        app.world_mut().trigger(RequestMusiclistImport { owner: second });
        app.update();
        assert_eq!(app.world().resource::<OpenCount>().0, 2);
        assert_eq!(app.world().resource::<AcceptedAddSuccesses>().0, 1);
    }

    #[test]
    fn musiclist_import_request_routes_file_without_musiclists_page_host() {
        let mut app = app();
        let owner = app.world_mut().spawn(Name::new("import-owner")).id();
        app.world_mut().trigger(RequestMusiclistImport { owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic.m3u8".to_string(),
        });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "duplicate.m3u8".to_string(),
        });
        app.update();

        assert_eq!(app.world().resource::<ImportSelections>().0.len(), 1);
        assert_eq!(app.world().resource::<ImportSelections>().0[0].owner, owner);
    }

    #[test]
    fn content_action_coordinator_reports_import_success_only_once() {
        let mut app = app();
        let import_owner = app.world_mut().spawn_empty().id();
        let next_owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner: import_owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic.m3u8".to_string(),
        });
        app.update();
        let origin = app.world().resource::<ImportSelections>().0[0];

        app.world_mut().trigger(ReportMusiclistImportActionSucceeded(origin));
        app.world_mut().trigger(ReportMusiclistImportActionSucceeded(origin));
        app.world_mut().trigger(RequestAddLibrary {
            owner: next_owner,
            network_mount: false,
        });
        app.update();

        assert_eq!(app.world().resource::<AcceptedImportSuccesses>().0, 1);
        assert_eq!(app.world().resource::<OpenCount>().0, 2);
    }

    #[test]
    fn musiclist_import_request_draft_failure_and_cancel_never_report_success() {
        let mut app = app();
        let draft_owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner: draft_owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic.m3u8".to_string(),
        });
        app.update();
        let failed_origin = app.world().resource::<ImportSelections>().0[0];
        app.world_mut()
            .trigger(ReportMusiclistImportActionFailed(failed_origin));
        app.world_mut()
            .trigger(ReportMusiclistImportActionSucceeded(failed_origin));

        let cancelled_owner = app.world_mut().spawn_empty().id();
        app.world_mut()
            .trigger(RequestMusiclistImport { owner: cancelled_owner });
        app.world_mut().trigger(CloseFolderBrowser);
        app.update();

        assert_eq!(app.world().resource::<AcceptedImportSuccesses>().0, 0);
    }

    #[test]
    fn committed_add_survives_source_destruction_until_completion() {
        let mut app = app();
        let owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestAddLibrary {
            owner,
            network_mount: false,
        });
        app.world_mut().trigger(BrowserSelected::Directory {
            purpose: PathBrowserPurpose::AddLibrary,
            path: "synthetic-library".into(),
        });
        app.world_mut().despawn(owner);
        app.update();
        let origin = app.world().resource::<AddSelections>().0[0];
        assert!(super::add_library_origin_is_current(app.world(), origin));
        app.world_mut().trigger(ReportAddLibraryActionSucceeded(origin));
        app.update();
        assert_eq!(app.world().resource::<AcceptedAddSuccesses>().0, 1);
    }

    #[test]
    fn content_actions_close_selection_and_import_drafts_when_owner_is_destroyed() {
        let mut app = app();
        let selecting_owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestAddLibrary {
            owner: selecting_owner,
            network_mount: false,
        });
        app.world_mut().entity_mut(selecting_owner).despawn();
        app.update();

        let import_owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner: import_owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic.m3u8".to_string(),
        });
        app.world_mut().entity_mut(import_owner).despawn();
        app.update();

        let origin = app.world().resource::<ImportSelections>().0[0];
        assert_eq!(app.world().resource::<DestroyedImports>().0.len(), 1);
        assert_eq!(app.world().resource::<DestroyedImports>().0[0].owner, import_owner);
        assert!(!musiclist_import_origin_is_current(app.world(), origin));
    }
}
