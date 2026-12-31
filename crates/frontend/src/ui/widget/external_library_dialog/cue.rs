//! A CUE publication belongs to its import, not to the (already closed) picker.
use super::*;
use crate::ui::{
    view::library::feedback::{LibraryLink, library_result},
    widget::folder_browser::{BrowserSelected, PathBrowserPurpose},
};
use lianyin_share::structs::invoke::{ImportCueInvoke, ImportCueReturn, LibraryInitialScan};
use ui_widget::controls::toast::{ShowToast, ToastContainer, ToastLevel, toast_item_bundle};

pub(super) fn selected(
    event: On<BrowserSelected>,
    mut commands: Commands,
    i18n: Res<I18n>,
    containers: Query<Entity, With<ToastContainer>>,
) {
    let BrowserSelected::File {
        purpose: PathBrowserPurpose::ImportCue { .. },
        path,
    } = event.event()
    else {
        return;
    };
    let path = path.clone();
    let progress = containers.single().ok().map(|container| {
        commands
            .spawn((
                toast_item_bundle(&i18n.t("library-cue-importing"), &ToastLevel::Info, 0),
                ChildOf(container),
            ))
            .id()
    });
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let outcome = ivk.import_cue(ImportCueInvoke { path }).await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Some(progress) = progress
                && let Ok(toast) = world.get_entity_mut(progress)
            {
                toast.despawn();
            }
            let i18n = world.resource::<I18n>();
            let toast = match outcome {
                Ok(ImportCueReturn::Published {
                    library_id,
                    reused,
                    initial_scan,
                }) => {
                    let (key, link, level) = match initial_scan {
                        LibraryInitialScan::Started => (
                            if reused {
                                "library-cue-reused"
                            } else {
                                "library-cue-imported"
                            },
                            LibraryLink::ViewMain,
                            ToastLevel::Success,
                        ),
                        LibraryInitialScan::AlreadyRunning => {
                            ("library-cue-scan-busy", LibraryLink::ManageMain, ToastLevel::Info)
                        }
                        LibraryInitialScan::StartFailed => {
                            ("library-cue-rescan", LibraryLink::ManageMain, ToastLevel::Warning)
                        }
                    };
                    return library_result(world, library_id, key, link, level);
                }
                Ok(ImportCueReturn::InvalidImage) => ShowToast::danger(i18n.t("library-cue-invalid")),
                Ok(ImportCueReturn::MainLibraryUnavailable) => {
                    ShowToast::danger(i18n.t("library-cue-main-unavailable"))
                }
                Ok(ImportCueReturn::DestinationConflict) => ShowToast::warning(i18n.t("library-cue-conflict")),
                Err(error) => {
                    warn!(%error, "CUE import failed");
                    ShowToast::danger(i18n.t("library-cue-failed"))
                }
            };
            world.trigger(toast);
        });
        Ok(queue)
    }));
}
