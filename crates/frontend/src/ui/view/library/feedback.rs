//! Library creation and import outlive their opener. Read the exact destination
//! only when the user follows the result, without changing the current page on completion.
use super::*;
use crate::i18n::I18n;
use ui_widget::controls::toast::{ShowToast, ToastContainer, ToastLevel, dismiss_on_activate, toast_with_action};

pub(crate) fn open_local_library(library_id: String) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .get_library(GetLibraryInvoke {
                ids: Some(vec![library_id.clone()]),
                ..Default::default()
            })
            .await
            .and_then(|libraries| {
                libraries
                    .into_iter()
                    .find(|library| library.meta.id == library_id)
                    .ok_or_else(|| anyhow::anyhow!("library no longer available"))
            });
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let navigation = result.and_then(|library| {
                let params = library_detail_args(&library.meta, None);
                let mut context = world
                    .get_resource_mut::<ResLibraryDetailContext>()
                    .ok_or_else(|| anyhow::anyhow!("library detail context unavailable"))?;
                context.meta = Some(library.meta);
                context.endpoint_id = None;
                with_page_navigation(world, |router| router.push(page_location(R_LIBRARY_DETAIL, params)))
                    .ok_or_else(|| anyhow::anyhow!("navigation unavailable"))?
            });
            if let Err(error) = navigation {
                warn!(%error, "could not open local library");
                world.trigger(ShowToast::warning(
                    world.resource::<I18n>().t("library-detail-load-failed"),
                ));
            }
        });
        Ok(cq)
    })
}

pub(crate) enum LibraryLink {
    OpenLocal,
    ViewMain,
    ManageMain,
}

pub(crate) fn library_result(
    world: &mut World,
    library_id: String,
    message: &str,
    link: LibraryLink,
    level: ToastLevel,
) {
    let Ok(container) = world.query_filtered::<Entity, With<ToastContainer>>().single(world) else {
        return;
    };
    let i18n = world.resource::<I18n>();
    let label = i18n.t(match link {
        LibraryLink::OpenLocal => "catalog-update-open-local",
        LibraryLink::ViewMain => "library-cue-view",
        LibraryLink::ManageMain => "library-cue-manage",
    });
    world.spawn((
        toast_with_action(&i18n.t(message), &level, 10000, move |row, owner| {
            row.spawn((
                ds::labelled_button(label, ButtonKind::Ghost, None),
                observe(
                    move |event: On<TapActivate>, mut commands: Commands, i18n: Res<I18n>| match link {
                        LibraryLink::ManageMain => crate::ui::widget::catalog_update_dialog::open_local_library_dialog(
                            &mut commands,
                            event.entity,
                            library_id.clone(),
                            i18n.t("library-default-name"),
                        ),
                        LibraryLink::OpenLocal | LibraryLink::ViewMain => {
                            commands.trigger(open_local_library(library_id.clone()));
                        }
                    },
                ),
                dismiss_on_activate(owner),
            ));
        }),
        ChildOf(container),
    ));
}
