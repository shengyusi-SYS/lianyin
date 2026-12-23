use super::*;
use crate::db::sqlite_store::catalog_scope::LIBRARY_CATALOG_SCOPE;

// ============================================================================
// Row 解析
// ============================================================================

pub(in crate::db::sqlite_store) fn row_to_music_list(row: &Row) -> rusqlite::Result<MusicList> {
    let kind_str: String = row.get("kind")?;
    let source_type_str: String = row.get("source_type")?;
    let sort_by_str: String = row.get("sort_by")?;
    let sort_order_str: String = row.get("sort_order_dir")?;
    let source_filter_str: Option<String> = row.get("source_filter")?;
    let source_mode: Option<String> = row.get("source_mode")?;
    let source_data_str: Option<String> = row.get("source_data")?;
    let source_data = source_data_str
        .map(|value| {
            serde_json::from_str::<ContentSource>(&value).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    12,
                    rusqlite::types::Type::Text,
                    anyhow!("Invalid music_list.source_data: {err}").into(),
                )
            })
        })
        .transpose()?;
    let source_type = match source_type_str.as_str() {
        "library" => SourceType::Library,
        "album" => SourceType::Album,
        "artist" => SourceType::Artist,
        "all_songs" => SourceType::AllSongs,
        "remote_library_browse_mirror" => SourceType::RemoteLibraryBrowseMirror,
        "remote_library_workspace_snapshot" => SourceType::RemoteLibraryWorkspaceSnapshot,
        "remote_musiclist_snapshot" => SourceType::RemoteMusiclistSnapshot,
        "explicit" => SourceType::Explicit,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                anyhow!("Unknown music_list.source_type: {source_type_str}").into(),
            ));
        }
    };

    Ok(MusicList {
        id: row.get("id")?,
        kind: match kind_str.as_str() {
            "collection" => ListKind::Collection,
            _ => ListKind::Queue,
        },
        name: row.get("name")?,
        description: row.get("description")?,
        note: row.get("note")?,
        cover: row.get("cover")?,
        creator: row.get("creator")?,
        source_type,
        source_filter: source_filter_str.and_then(|s| serde_json::from_str(&s).ok()),
        sort_by: sort_field_from_str(&sort_by_str),
        sort_order: match sort_order_str.as_str() {
            "desc" => SortOrder::Desc,
            _ => SortOrder::Asc,
        },
        baseline_revision: row.get::<_, i64>("baseline_revision")?.max(0) as u64,
        shared: row.get("shared")?,
        source_mode,
        source_data,
        music_count: row.get("music_count")?,
        is_visible: row.get("is_visible")?,
    })
}

pub(in crate::db) fn sort_field_from_str(s: &str) -> SortField {
    match s {
        "title" => SortField::Title,
        "artist" => SortField::Artist,
        "album" => SortField::Album,
        "year" => SortField::Year,
        "duration" => SortField::Duration,
        "genre" => SortField::Genre,
        "artist_letter" => SortField::ArtistLetter,
        "play_count" => SortField::PlayCount,
        "date_added" => SortField::DateAdded,
        "file_modified" => SortField::FileModified,
        "random" => SortField::Random,
        _ => SortField::SortOrder,
    }
}

pub(in crate::db) fn sort_field_to_str(sf: &SortField) -> &'static str {
    match sf {
        SortField::Title => "title",
        SortField::Artist => "artist",
        SortField::Album => "album",
        SortField::Year => "year",
        SortField::Duration => "duration",
        SortField::Genre => "genre",
        SortField::ArtistLetter => "artist_letter",
        SortField::PlayCount => "play_count",
        SortField::DateAdded => "date_added",
        SortField::FileModified => "file_modified",
        SortField::Random => "random",
        SortField::SortOrder => "sort_order",
    }
}

pub(super) fn source_type_to_str(st: &SourceType) -> &'static str {
    match st {
        SourceType::Explicit => "explicit",
        SourceType::Library => "library",
        SourceType::Album => "album",
        SourceType::Artist => "artist",
        SourceType::AllSongs => "all_songs",
        SourceType::RemoteLibraryBrowseMirror => "remote_library_browse_mirror",
        SourceType::RemoteLibraryWorkspaceSnapshot => "remote_library_workspace_snapshot",
        SourceType::RemoteMusiclistSnapshot => "remote_musiclist_snapshot",
    }
}

pub(super) fn remote_musiclist_snapshot_identity(list: &MusicList) -> Result<(String, String)> {
    let filter = list
        .source_filter
        .as_ref()
        .ok_or_else(|| anyhow!("remote musiclist snapshot missing source_filter"))?;
    let endpoint_id = filter
        .get("endpoint_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("remote musiclist snapshot missing endpoint_id"))?;
    let musiclist_id = filter
        .get("musiclist_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("remote musiclist snapshot missing musiclist_id"))?;
    Ok((endpoint_id.to_string(), musiclist_id.to_string()))
}

pub(super) fn musiclist_detail_read_allowed(list: &MusicList) -> Result<bool> {
    if list.is_visible {
        return Ok(true);
    }
    if list.source_type != SourceType::RemoteMusiclistSnapshot {
        return Ok(false);
    }
    remote_musiclist_snapshot_identity(list)?;
    Ok(true)
}

pub(super) fn kind_to_str(k: &ListKind) -> &'static str {
    match k {
        ListKind::Queue => "queue",
        ListKind::Collection => "collection",
    }
}

pub(in crate::db) fn sort_order_to_str(so: &SortOrder) -> &'static str {
    match so {
        SortOrder::Asc => "asc",
        SortOrder::Desc => "desc",
    }
}

pub(super) fn row_to_playlist_track_entry(row: &Row) -> rusqlite::Result<PlaylistTrackEntry> {
    Ok(PlaylistTrackEntry {
        live_source: None,
        entry_id: row.get("entry_id")?,
        sort_order: row.get("sort_order")?,
        music_id: row.get("entry_music_id")?,
        music: row_to_music_meta(row)?,
    })
}

fn favorite_cover_snapshot(list: &MusicList) -> String {
    list.source_data
        .as_ref()
        .filter(|source| source.mode == SharedContentMode::Favorited)
        .and_then(|source| source.resolved_cover_hash_snapshot.clone())
        .unwrap_or_default()
}

fn resolve_first_explicit_track_cover_hash(conn: &Connection, list_id: &str) -> Result<String> {
    conn.query_row(
        "SELECT COALESCE(NULLIF(m.album_cover_hash, ''), NULLIF(m.cover_hash, ''), '') \
             FROM list_music lm \
             LEFT JOIN music_identity_redirect identity ON identity.previous_id = lm.music_id \
             JOIN music m ON m.id = COALESCE(identity.effective_id, lm.music_id) \
             WHERE lm.list_id = ?1 \
             ORDER BY lm.sort_order ASC, lm.entry_id ASC \
             LIMIT 1",
        params![list_id],
        |row| row.get(0),
    )
    .optional()
    .map(|value| value.unwrap_or_default())
    .map_err(Into::into)
}

pub(in crate::db::sqlite_store) fn resolve_music_list_display_meta_in_conn(
    conn: &Connection,
    music_list: MusicList,
) -> Result<MusicListDisplayMeta> {
    let resolved_cover_hash = if !music_list.cover.is_empty() {
        music_list.cover.clone()
    } else if music_list.source_mode.as_deref() == Some("Favorited")
        || music_list
            .source_data
            .as_ref()
            .map(|source| source.mode == SharedContentMode::Favorited)
            .unwrap_or(false)
    {
        favorite_cover_snapshot(&music_list)
    } else if music_list.kind == ListKind::Collection && music_list.source_type == SourceType::Explicit {
        resolve_first_explicit_track_cover_hash(conn, &music_list.id)?
    } else {
        String::new()
    };

    Ok(MusicListDisplayMeta {
        music_list,
        resolved_cover_hash,
    })
}

// ============================================================================
// 辅助函数
// ============================================================================

/// 根据 source_type + source_filter 构造 WHERE 子句和参数列表
/// 返回 (where_clause, params)，参数编号从 ?1 开始
pub(super) fn source_where_clause(list: &MusicList) -> (String, Vec<String>) {
    match list.source_type {
        SourceType::Library => {
            let library_id = list
                .source_filter
                .as_ref()
                .and_then(|v| v.get("library_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            (LIBRARY_CATALOG_SCOPE.to_string(), vec![library_id.to_string()])
        }
        SourceType::Album => {
            let album = list
                .source_filter
                .as_ref()
                .and_then(|v| v.get("album"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let album_artist = list
                .source_filter
                .as_ref()
                .and_then(|v| v.get("album_artist"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            (
                "album = ?1 AND album_artist = ?2".to_string(),
                vec![album.to_string(), album_artist.to_string()],
            )
        }
        SourceType::Artist => {
            let artist = list
                .source_filter
                .as_ref()
                .and_then(|v| v.get("artist"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            ("artist = ?1".to_string(), vec![artist.to_string()])
        }
        SourceType::AllSongs => ("1=1".to_string(), vec![]),
        SourceType::Explicit
        | SourceType::RemoteLibraryBrowseMirror
        | SourceType::RemoteLibraryWorkspaceSnapshot
        | SourceType::RemoteMusiclistSnapshot => {
            // Explicit/远端库快照类型不用 music 表 WHERE，调用方另行处理
            ("1=1".to_string(), vec![])
        }
    }
}

/// 从 MusicMeta 提取 keyset 游标值
pub(super) fn keyset_cursor_from_meta(meta: &MusicMeta, sort_by: &SortField) -> rusqlite::Result<MusicCursor> {
    Ok(MusicCursor {
        member_id: None,
        sort_value: row_sort_value_from_meta(meta, sort_by).ok_or(rusqlite::Error::InvalidQuery)?,
        id: meta.id.clone(),
    })
}
