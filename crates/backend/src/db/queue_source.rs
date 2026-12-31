//! A source descriptor specifies which ordered occurrences go into the queue.
//! Provider choices belong to playback and must not affect that identity.

use super::sqlite_store::{sort_field_from_str, sort_field_to_str, sort_order_to_str};
use super::{AppDb, CompleteSourceDescriptor, MusicId, MusicList, SortField, SortOrder};
use anyhow::{Result, ensure};
use lianyin_share::structs::{
    invoke::{LibraryPlayScope, ResourceFileTarget, SourceSortDescriptor},
    music::CatalogTrackRef,
    music_list::{ListKind, SourceType},
    zone_control::{
        SourceQueueReusePolicy, ZoneQueueEdit, ZoneQueueSource, ZoneQueueSubmission, ZoneQueueSubmissionEntry,
    },
};

const OPENED_FILES: &str = "opened_files";

/// One queue per standalone playlist. Its path is local to the opener,
/// so only a stable opaque key belongs in a shared workspace.
pub(crate) fn file_source(endpoint: lianyin_share::EndpointId, file: &ResourceFileTarget) -> Result<ZoneQueueSource> {
    let filter = match file {
        ResourceFileTarget::Opened(batch) => {
            let mut filter = serde_json::json!({"purpose": OPENED_FILES});
            if let [path] = batch.files.as_slice()
                && batch.skipped_files == 0
                && crate::playlist_file::parser::playlist_format(path).is_some()
            {
                let key = blake3::hash(lianyin_share::normalize_path(path).as_bytes());
                filter["playlist"] = key.to_string().into();
            }
            filter
        }
        ResourceFileTarget::Cache(_) => serde_json::json!({"purpose": "audio_cache"}),
        ResourceFileTarget::Library { .. } => serde_json::json!({"purpose": "resource_file"}),
    };
    Ok(ZoneQueueSource::from_scope(
        endpoint,
        SourceType::Explicit,
        filter,
        SourceQueueReusePolicy::SameBaselineSequence,
    )?)
}

/// User edits take ownership of the opened-files queue. A playback mode
/// change preserves the queue contents and therefore its reuse scope.
pub(super) fn detach_on_edit(filter: &serde_json::Value, edit: &ZoneQueueEdit) -> bool {
    let source = filter.pointer("/zone_source/source_filter").unwrap_or(filter);
    source.get("purpose").and_then(|purpose| purpose.as_str()) == Some(OPENED_FILES)
        && !matches!(edit, ZoneQueueEdit::SetPlaybackOrder { .. })
}

pub(crate) fn source_sort_json(sort: &SourceSortDescriptor) -> serde_json::Value {
    serde_json::json!({
        "field": sort_field_to_str(&sort.field),
        "order": sort_order_to_str(&sort.order),
    })
}

pub(crate) fn remote_filter(
    endpoint_id: &str,
    library_id: &str,
    include_children: bool,
    scope: LibraryPlayScope,
    sort: &SourceSortDescriptor,
) -> serde_json::Value {
    serde_json::json!({
        "endpoint_id": endpoint_id,
        "library_id": library_id,
        "include_children": include_children,
        "play_scope": match scope {
            LibraryPlayScope::Directory => "directory",
            LibraryPlayScope::AllSubtree => "all_subtree",
        },
        "sort": source_sort_json(sort),
    })
}

pub(crate) fn track_submission(tracks: Vec<CatalogTrackRef>) -> ZoneQueueSubmission {
    ZoneQueueSubmission {
        summaries: vec![],
        entries: tracks
            .into_iter()
            .map(|track| ZoneQueueSubmissionEntry::track(track.music_id, track.member_id))
            .collect(),
    }
}

fn source_descriptor(list: &MusicList) -> Result<CompleteSourceDescriptor> {
    let filter = list.source_filter.as_ref().unwrap_or(&serde_json::Value::Null);
    let catalog = filter
        .get("catalog")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value::<lianyin_share::structs::query::CatalogObjectRef>(v.clone()))
        .transpose()?;
    ensure!(
        catalog.as_ref().is_none_or(|r| r.scope.endpoint_id.is_none()),
        "Remote catalog snapshot missing; refresh the source"
    );
    let sort = SourceSortDescriptor {
        field: filter["sort"]["field"]
            .as_str()
            .map(sort_field_from_str)
            .unwrap_or(match list.source_type {
                SourceType::Album | SourceType::Artist => SortField::Album,
                _ => SortField::Title,
            }),
        order: if filter["sort"]["order"].as_str() == Some("desc") {
            SortOrder::Desc
        } else {
            SortOrder::Asc
        },
    };
    Ok(match list.source_type {
        SourceType::Library => {
            let include_children = filter["include_children"].as_bool().unwrap_or(false);
            CompleteSourceDescriptor::Library {
                library_id: filter["library_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("library source missing"))?
                    .into(),
                include_children,
                play_scope: if include_children {
                    LibraryPlayScope::AllSubtree
                } else {
                    LibraryPlayScope::Directory
                },
                sort,
                visible_music_ids_hint: Vec::new(),
            }
        }
        SourceType::Album => {
            let artist = filter["album_artist"].as_str().unwrap_or_default();
            let exact = filter[super::ALBUM_ARTIST_EXACT_FILTER_KEY].as_bool().unwrap_or(false) || !artist.is_empty();
            CompleteSourceDescriptor::Album {
                catalog,
                album_name: filter["album"].as_str().unwrap_or_default().into(),
                album_artist: exact.then(|| artist.to_owned()),
                sort,
                visible_music_ids_hint: Vec::new(),
            }
        }
        SourceType::Artist => CompleteSourceDescriptor::Artist {
            catalog,
            artist_name: filter["artist"].as_str().unwrap_or_default().into(),
            sort,
            visible_music_ids_hint: Vec::new(),
        },
        SourceType::AllSongs => CompleteSourceDescriptor::AllSongs {
            filter: filter["filter"].as_str().unwrap_or_default().to_owned(),
            personal: filter["personal"].as_bool().unwrap_or_default(),
            sort,
            visible_music_ids_hint: Vec::new(),
        },
        _ => anyhow::bail!("List has no catalog source"),
    })
}

impl AppDb {
    /// Reopen edited queues as captured. Only an unmaterialized catalog
    /// source can be expanded again. The caller owns the selection guard.
    pub(crate) fn resolve_list_ids(
        &self,
        list: &MusicList,
        commit: impl FnOnce(&MusicList, &ZoneQueueSubmission) -> Result<()>,
    ) -> Result<Vec<MusicId>> {
        let queue = list.kind == ListKind::Queue;
        ensure!(
            !queue || list.source_type != SourceType::RemoteLibraryBrowseMirror,
            "remote_library_snapshot_not_ready"
        );
        let stored_only = matches!(
            list.source_type,
            SourceType::Explicit
                | SourceType::RemoteLibraryBrowseMirror
                | SourceType::RemoteLibraryWorkspaceSnapshot
                | SourceType::RemoteMusiclistSnapshot
        );
        if stored_only || queue {
            let ids = self.get_list_music_ids(&list.id)?;
            if !ids.is_empty() || stored_only {
                ensure!(
                    !queue || !ids.is_empty() || list.music_count == 0,
                    "Queue snapshot missing for {}",
                    list.id
                );
                return Ok(ids);
            }
        }
        let tracks = self.resolve_complete_source_tracks(&source_descriptor(list)?)?;
        let ids = tracks.iter().map(|t| t.music_id.clone()).collect();
        if queue {
            let mut snapshot = list.clone();
            snapshot.music_count = tracks.len() as i64;
            commit(&snapshot, &track_submission(tracks))?;
        }
        Ok(ids)
    }

    pub(crate) fn install_queue_snapshot(&self, list: &MusicList, content: &ZoneQueueSubmission) -> Result<()> {
        self.sqlite.install_queue_snapshot(list, content)
    }
}
