//! Copied files join the existing library/scan owner, never a picker URL source.
use super::*;
use crate::plugin::ios_files;
use lianyin_share::structs::invoke::{LibraryInitialScan, RescanLibraryInvoke};

pub(crate) fn import_audio_task(
    origin: crate::ui::view::content_actions::ContentActionOrigin,
    window: bevy::window::RawHandleWrapper,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = ios_files::import_audio(window).await;
        let mut registered = false;
        let mut scan_started = false;
        let mut refresh = CommandQueue::default();
        if let Ok(outcome) = &result
            && !outcome.copied.is_empty()
        {
            let root = outcome.copied[0].parent().expect("copied files have a managed parent");
            if let Ok(libraries) = ivk
                .get_library(GetLibraryInvoke {
                    ids: None,
                    parent_filter: ParentFilter::Root,
                })
                .await
            {
                if let Some(library) = libraries.iter().find(|library| {
                    library.private.source.is_none() && std::path::Path::new(&library.meta.path) == root
                }) {
                    registered = true;
                    // An existing scan may predate these copies. A busy receipt
                    // keeps the files and directs the user to the normal scan.
                    scan_started = ivk
                        .rescan_library(RescanLibraryInvoke {
                            id: library.meta.id.clone(),
                        })
                        .await
                        .is_ok();
                } else if let Ok(added) = ivk
                    .add_library(AddLibraryInvoke {
                        folder_path: root.to_string_lossy().into_owned(),
                        ..Default::default()
                    })
                    .await
                {
                    registered = true;
                    scan_started = added.initial_scan == LibraryInitialScan::Started;
                }
            }
            refresh = refresh_local_libraries(&ivk).await;
        }
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            // A committed import still invalidates reads if its page went away.
            if let Ok(outcome) = &result
                && !outcome.copied.is_empty()
            {
                invalidate_local_library_reads(world);
            }
            if !add_library_origin_is_current(world, origin) {
                return;
            }
            refresh.apply(world);
            let i18n = world.resource::<crate::i18n::I18n>();
            let toast = match result {
                Ok(outcome) if outcome.copied.is_empty() && outcome.failed == 0 => None,
                Ok(outcome) if !outcome.copied.is_empty() => {
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("count", outcome.copied.len() as i64);
                    args.set("failed", outcome.failed as i64);
                    let key = if !registered {
                        "ios-import-register-failed"
                    } else if !scan_started {
                        "ios-import-scan-pending"
                    } else if outcome.failed != 0 {
                        "ios-import-partial"
                    } else {
                        "ios-import-success"
                    };
                    Some(if registered && scan_started && outcome.failed == 0 {
                        ui_widget::ShowToast::success(i18n.t_args(key, &args))
                    } else {
                        ui_widget::ShowToast::warning(i18n.t_args(key, &args))
                    })
                }
                _ => Some(ui_widget::ShowToast::warning(i18n.t("ios-import-failed"))),
            };
            if let Some(toast) = toast {
                world.trigger(toast.duration_ms(6000));
            }
            if registered {
                show_added_library(world, origin.owner);
                world.commands().trigger(ReportAddLibraryActionSucceeded(origin));
            } else {
                world.commands().trigger(ReportAddLibraryActionFailed(origin));
            }
        });
        Ok(cq)
    })
}
