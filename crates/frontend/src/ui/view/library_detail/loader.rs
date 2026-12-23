use anyhow::{Result, ensure};
use lianyin_share::structs::{
    invoke::{
        GetLibraryInvoke, GetRemoteLibraryInvoke, GetRemoteLibraryMusicsInvoke, InvokeSenderTrait, ParentFilter,
        RemoteLibraryReadScope, RemoteLibraryScopeError, SourceSortDescriptor,
    },
    library::{Library, LibraryMeta},
    music::MusicMeta,
    music_list::{SortField, SortOrder},
};
use tracing::{debug, error};

use crate::invoke_sender::InvokeSender;

#[derive(Default)]
pub(super) struct LoadedLibraryDetailData {
    pub current_lib_opt: Option<Library>,
    pub back_parent_meta_opt: Option<lianyin_share::structs::library::LibraryMeta>,
    pub children_libs: Vec<Library>,
    pub music_metas: Vec<MusicMeta>,
    pub total_count: usize,
    pub fully_loaded: bool,
    pub next_cursor: Option<lianyin_share::structs::query::MusicCursor>,
}

pub(super) async fn load_library_detail_data(
    ivk: &InvokeSender,
    lib_id: &str,
    endpoint_id: Option<&str>,
    remote_scope: Option<&RemoteLibraryReadScope>,
    sort_by: SortField,
    sort_order: SortOrder,
    cursor: Option<lianyin_share::structs::query::MusicCursor>,
) -> Result<LoadedLibraryDetailData> {
    let mut next_cursor = None;
    let (current_lib_opt, back_parent_meta_opt, children_libs, music_metas, total_count, fully_loaded) =
        if let Some(eid) = endpoint_id {
            let remote_libs = match ivk
                .get_remote_library(GetRemoteLibraryInvoke {
                    endpoint_id: Some(eid.to_string()),
                    ids: Some(vec![lib_id.to_string()]),
                    ..Default::default()
                })
                .await
            {
                Ok(libs) => {
                    debug!(count = libs.len(), lib_id = %lib_id, "Remote library response received");
                    libs
                }
                Err(e) => {
                    error!(error = %e, lib_id = %lib_id, endpoint = %eid, "Failed to fetch remote library");
                    return Err(e);
                }
            };
            let current_lib = remote_libs
                .into_iter()
                .flat_map(|(_, libs)| libs)
                .find(|lib| lib.meta.id == lib_id);

            if let Some(ref current) = current_lib {
                debug!(
                    children_count = current.stats.children_count,
                    music_count = current.stats.music_count,
                    "Remote parent library loaded"
                );
                // The projected parent ID is enough to navigate back. The parent page loads its own data.
                let back_parent_meta = current.parent_id.clone().map(|id| LibraryMeta {
                    id,
                    ..Default::default()
                });
                let children = if current.stats.children_count == 0 {
                    Vec::new()
                } else {
                    let children = ivk
                        .get_remote_library(GetRemoteLibraryInvoke {
                            endpoint_id: Some(eid.to_string()),
                            ids: None,
                            parent_filter: ParentFilter::ChildOf(current.meta.id.clone()),
                        })
                        .await;
                    match children {
                        Err(error)
                            if matches!(
                                error.downcast_ref::<RemoteLibraryScopeError>(),
                                Some(RemoteLibraryScopeError::Unavailable)
                            ) =>
                        {
                            return Ok(LoadedLibraryDetailData {
                                fully_loaded: true,
                                ..Default::default()
                            });
                        }
                        result => result?.into_iter().flat_map(|(_, libraries)| libraries).collect(),
                    }
                };
                let scope = remote_scope.cloned().unwrap_or_else(|| RemoteLibraryReadScope {
                    page_instance_id: String::new(),
                    request_generation: 0,
                    endpoint_id: eid.to_string(),
                    library_id: lib_id.to_string(),
                    sort: SourceSortDescriptor {
                        field: sort_by,
                        order: sort_order,
                    },
                });
                let remote_musics = match ivk
                    .get_remote_library_musics(GetRemoteLibraryMusicsInvoke {
                        scope,
                        library_name: current.meta.name.clone(),
                    })
                    .await
                {
                    Ok(paginated) => {
                        debug!(
                            count = paginated.items.len(),
                            raw_total = paginated.raw_total_count,
                            display_total = paginated.display_total_count,
                            "Remote library musics fetched"
                        );
                        paginated
                    }
                    Err(e) => {
                        error!(error = %e, lib_id = %lib_id, "Failed to fetch remote library musics");
                        return Err(e);
                    }
                };

                ensure!(
                    remote_musics.fully_loaded,
                    "remote library detail requires fully loaded directory before showing UI"
                );

                let remote_metas = remote_musics.items;
                let total_count = remote_musics.display_total_count as usize;
                let fully_loaded = remote_musics.fully_loaded;
                (
                    Some(current.clone()),
                    back_parent_meta,
                    children,
                    remote_metas,
                    total_count,
                    fully_loaded,
                )
            } else {
                debug!(lib_id = %lib_id, endpoint = %eid, "Remote library is unavailable");
                (None, None, vec![], vec![], 0, true)
            }
        } else {
            let parent_libs = ivk
                .get_library(GetLibraryInvoke {
                    ids: Some(vec![lib_id.to_string()]),
                    ..Default::default()
                })
                .await?;
            if let Some(current) = parent_libs.into_iter().next() {
                let back_parent_meta = if let Some(parent_id) = current.parent_id.as_deref() {
                    ivk.get_library(GetLibraryInvoke {
                        ids: Some(vec![parent_id.to_string()]),
                        ..Default::default()
                    })
                    .await?
                    .into_iter()
                    .next()
                    .map(|lib| lib.meta)
                } else {
                    None
                };
                let children_fut = ivk.get_library(GetLibraryInvoke {
                    ids: None,
                    parent_filter: ParentFilter::ChildOf(current.meta.id.clone()),
                });
                let musics_fut = ivk.get_library_musics(
                    lianyin_share::structs::query::GetLibraryMusicsQuery {
                        personal: false,
                        library_id: lib_id.to_string(),
                        cursor: cursor.clone(),
                        limit: 200,
                        sort_by,
                        sort_order,
                        has_file: false,
                        include_total: true,
                    }
                    .into(),
                );
                let (children, result) = tokio::try_join!(children_fut, musics_fut)?;
                let count = result.total as usize;
                let fully_loaded = cursor.is_none() && !result.has_more && result.items.len() == count;
                next_cursor = result.next_cursor.filter(|_| result.has_more);
                (
                    Some(current),
                    back_parent_meta,
                    children,
                    result.items,
                    count,
                    fully_loaded,
                )
            } else {
                (None, None, vec![], vec![], 0, true)
            }
        };

    Ok(LoadedLibraryDetailData {
        current_lib_opt,
        back_parent_meta_opt,
        children_libs,
        music_metas,
        total_count,
        fully_loaded,
        next_cursor,
    })
}
