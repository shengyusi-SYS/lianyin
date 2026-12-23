use super::{backend_error, invalid_argument, to_value, validate_page};
use crate::cli::{
    budget::ResponseBudget,
    contract::{CliError, LibraryCommand, LibraryListScope},
    invoke_client::InvokeClient,
};
use lianyin_share::structs::{
    catalog_metadata::CatalogUpdateTarget,
    invoke::{
        AddExternalLibraryInvoke, AddLibraryInvoke, GetLibraryPageInvoke, GetLocalRootLibraryScanPageInvoke,
        InvokeSenderTrait, ParentFilter, RemoveLibraryInvoke, RemoveLibraryRejection, RemoveLibraryReturn,
        RescanAllLibrariesInvoke, RescanLibraryInvoke, SearchMusicsInvoke, SetCatalogSubscriptionAutoUpdateInvoke,
        SetLibraryScanPolicyInvoke, UpdateLibrarySharedInvoke,
    },
    music_list::{SortField, SortOrder},
    query::SearchMusicsQuery,
};
use serde_json::{Value, json};

pub(super) async fn dispatch(
    client: &InvokeClient,
    command: LibraryCommand,
    request_id: &str,
) -> Result<Value, CliError> {
    match command {
        LibraryCommand::List {
            ids,
            scope,
            cursor,
            limit,
        } => {
            validate_page(limit)?;
            let parent_filter = match scope {
                LibraryListScope::Any => ParentFilter::Any,
                LibraryListScope::Root => ParentFilter::Root,
                LibraryListScope::Parent { parent_id } => ParentFilter::ChildOf(parent_id),
            };
            let ids = (!ids.is_empty()).then_some(ids);
            ResponseBudget::new(request_id)?
                .fit_query(limit, |limit| {
                    let query = GetLibraryPageInvoke {
                        ids: ids.clone(),
                        parent_filter: parent_filter.clone(),
                        cursor: cursor.clone(),
                        limit,
                    };
                    async move {
                        let page = client.get_library_page(query).await.map_err(backend_error)?;
                        Ok((page.items.len(), to_value(page)?))
                    }
                })
                .await
        }
        LibraryCommand::Add { path, network_mount } => {
            if path.trim().is_empty() {
                return Err(invalid_argument("path must not be empty"));
            }
            let result = client
                .add_library(AddLibraryInvoke {
                    folder_path: path,
                    network_mount,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({
                "message": result.msg,
                "library_id": result.library_id,
                "initial_scan": result.initial_scan,
                "scan": result.scan,
            }))
        }
        LibraryCommand::AddExternal {
            name,
            source_id,
            scope,
            auto_update,
        } => to_value(
            client
                .add_external_library(AddExternalLibraryInvoke {
                    name,
                    source_id,
                    scope,
                    auto_update,
                })
                .await
                .map_err(backend_error)?,
        ),
        LibraryCommand::SetScanPolicy {
            library_id,
            retention,
            network_mount,
            basic_mode,
            auto_watch,
        } => {
            if retention.is_none() && network_mount.is_none() && basic_mode.is_none() && auto_watch.is_none() {
                return Err(invalid_argument("specify a library policy change"));
            }
            to_value(
                client
                    .set_library_scan_policy(SetLibraryScanPolicyInvoke {
                        library_id,
                        retention: match retention.as_deref() {
                            None => None,
                            Some("inherit") => Some(None),
                            Some(value) => Some(Some(value.parse().map_err(invalid_argument)?)),
                        },
                        network_mount,
                        basic_mode,
                        auto_watch,
                    })
                    .await
                    .map_err(backend_error)?,
            )
        }
        LibraryCommand::SetAutoUpdate { library_id, enabled } => {
            client
                .set_catalog_subscription_auto_update(SetCatalogSubscriptionAutoUpdateInvoke {
                    target: CatalogUpdateTarget::Library(library_id.clone()),
                    enabled,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "library_id": library_id, "auto_update": enabled }))
        }
        LibraryCommand::SetShared { library_id, enabled } => {
            client
                .update_library_shared(UpdateLibrarySharedInvoke {
                    library_id: library_id.clone(),
                    shared: enabled,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "library_id": library_id, "shared": enabled }))
        }
        LibraryCommand::Remove { library_id } => {
            let result = client
                .remove_library(RemoveLibraryInvoke { id: library_id })
                .await
                .map_err(backend_error)?;
            match result {
                RemoveLibraryReturn::Removed => Ok(json!({ "outcome": "removed" })),
                RemoveLibraryReturn::Rejected(RemoveLibraryRejection::NotFound) => {
                    Err(backend_error("library no longer exists"))
                }
                RemoveLibraryReturn::Rejected(RemoveLibraryRejection::RootBusy) => {
                    Err(backend_error("library is busy; wait for its scan to finish and retry"))
                }
            }
        }
        LibraryCommand::Scan { library_id } => {
            let scan = client
                .rescan_library(RescanLibraryInvoke { id: library_id.clone() })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "accepted": true, "library_id": library_id, "scan": scan }))
        }
        LibraryCommand::ScanAll => {
            let result = client
                .rescan_all_libraries(RescanAllLibrariesInvoke)
                .await
                .map_err(backend_error)?;
            to_value(result)
        }
        LibraryCommand::ScanStop {
            library_id,
            activity_id,
        } => {
            use lianyin_share::structs::{invoke::StopRootScanInvoke, library::RootScanStopReturn};
            if library_id.trim().is_empty() || activity_id.trim().is_empty() {
                return Err(invalid_argument("library-id and activity-id must not be empty"));
            }
            let result = client
                .stop_root_scan(StopRootScanInvoke {
                    library_id,
                    activity_id,
                })
                .await
                .map_err(backend_error)?;
            match result {
                RootScanStopReturn::Rejected(reason) => Err(backend_error(format!(
                    "scan stop rejected: {reason:?}; query scan-status for the current activity"
                ))),
                accepted => to_value(accepted),
            }
        }
        LibraryCommand::ScanStatus {
            library_id,
            cursor,
            limit,
        } => {
            validate_page(limit)?;
            if let Some(library_id) = library_id {
                if cursor.is_some() {
                    return Err(invalid_argument("a single root status does not accept a page cursor"));
                }
                return to_value(
                    client
                        .get_root_scan_status(lianyin_share::structs::invoke::GetRootScanStatusInvoke { library_id })
                        .await
                        .map_err(backend_error)?,
                );
            }
            ResponseBudget::new(request_id)?
                .fit_query(limit, |limit| {
                    let query = GetLocalRootLibraryScanPageInvoke {
                        cursor: cursor.clone(),
                        limit,
                    };
                    async move {
                        let page = client
                            .get_local_root_library_scan_page(query)
                            .await
                            .map_err(backend_error)?;
                        Ok((page.items.len(), to_value(page)?))
                    }
                })
                .await
        }
        LibraryCommand::Tracks {
            library_id,
            cursor,
            limit,
        } => {
            validate_page(limit)?;
            validate_library_scope(library_id.as_deref())?;
            ResponseBudget::new(request_id)?.fit_query(limit, |limit| {
                let library_id = library_id.clone();
                let query = lianyin_share::structs::query::GetLibraryMusicsQuery {
                    personal: false,
                        library_id: library_id.clone().unwrap_or_default(),
                        cursor: cursor.clone(),
                        limit,
                        sort_by: SortField::Title,
                        sort_order: SortOrder::Asc,
                        has_file: false,
                        include_total: false,
                    }.into();
                async move {
                    let page = client.get_library_musics(query).await.map_err(backend_error)?;
                    let count = page.items.len();
                    let result = json!({"library_id": library_id, "items": page.items, "has_more": page.has_more, "next_cursor": page.next_cursor});
                    Ok((count, super::local_selections(result,&page.items)))
                }
            }).await
        }
        LibraryCommand::Search {
            library_id,
            keyword,
            offset,
            limit,
        } => {
            validate_page(limit)?;
            validate_library_scope(library_id.as_deref())?;
            if keyword.trim().is_empty() {
                return Err(invalid_argument("keyword must not be empty"));
            }
            let result = client
                .search_musics(SearchMusicsInvoke {
                    library_id: library_id.clone(),
                    query: SearchMusicsQuery {
                        keyword,
                        offset,
                        limit,
                        match_mode: Default::default(),
                        sort_by: None,
                        sort_order: None,
                    },
                })
                .await
                .map_err(backend_error)?;
            ResponseBudget::new(request_id)?.fit_prefix(result.items.len(), |count| {
                let has_more = result.has_more || count < result.items.len();
                super::local_selections(
                    json!({
                        "library_id": library_id, "items": &result.items[..count],
                        "total": result.total, "display_total": result.display_total,
                        "next_cursor": null, "has_more": has_more,
                        "next_offset": has_more.then_some(u64::from(offset) + count as u64),
                    }),
                    &result.items[..count],
                )
            })
        }
    }
}

fn validate_library_scope(library_id: Option<&str>) -> Result<(), CliError> {
    if library_id.is_some_and(|id| id.trim().is_empty()) {
        return Err(invalid_argument(
            "library-id must not be empty; omit it to query all adopted records",
        ));
    }
    Ok(())
}
