//! Saved music, independent of Zone queues. The same handlers as the UI
//! resolve music identities, enforce edit rights and own import drafts.
use super::{CliError, InvokeClient, backend_error, invalid_argument, page::collection_page, to_value, validate_page};
use crate::cli::{
    budget::ResponseBudget,
    contract::{CatalogUpdateSummary, MusicCommand, PlaylistCommand},
};
use lianyin_share::structs::{
    invoke::{
        AppendMusiclistEntryInvoke, CancelMusiclistImportDraftInvoke, CatalogInitialUpdate,
        ConfirmMusiclistImportDraftInvoke, CreateMusiclistImportDraftInvoke, CreateMusiclistImportDraftReturn,
        CreateMusiclistInvoke, DeleteMusiclistInvoke, ExportMusiclistM3u8Invoke, ExportMusiclistM3u8Return,
        FavoriteRemoteMusiclistInvoke, GetMusicFileDetailInvoke, GetMusicLikeStateInvoke, GetMusicLikeStateReturn,
        GetMusicLyricsInvoke, GetMusiclistInvoke, GetRemoteSharedMusiclistsInvoke, InvokeSenderTrait,
        MoveMusiclistEntryInvoke, MusicFileDetailTarget, RemoveMusiclistEntryInvoke, SetMusicLikedInvoke,
        SetMusicLikedReturn, UnfavoriteMusiclistInvoke, UpdateMusiclistSharedInvoke,
    },
    lyrics::{LyricsStatus, MusicLyrics},
};
use serde_json::{Value, json};

pub(super) async fn music(client: &InvokeClient, command: MusicCommand, request_id: &str) -> Result<Value, CliError> {
    match command {
        MusicCommand::Detail { music_id, member_id } => {
            let mut detail = client
                .get_music_file_detail(GetMusicFileDetailInvoke {
                    target: MusicFileDetailTarget::Music(music_id),
                    original_id: None,
                })
                .await
                .map_err(backend_error)?;
            if !detail.select_member(member_id) {
                return Err(backend_error("catalog_selection_changed"));
            }
            Ok(json!({
                "selection":detail.display_music().meta.selection,"selections":detail.selections(),
                "positions":detail.positions,
                "music_id": detail.catalog_music_id, "meta": detail.display_music().meta, "detail": detail.music.detail,
                "selected_resource": detail.selected_resource, "resources": detail.resources,
            }))
        }
        MusicCommand::Lyrics {
            music_id,
            offset,
            limit,
        } => {
            validate_page(limit)?;
            let lyrics = client
                .get_music_lyrics(GetMusicLyricsInvoke { music_id })
                .await
                .map_err(backend_error)?;
            lyrics_page(lyrics, offset, limit, request_id)
        }
        MusicCommand::Liked { music_id, selection } => match client
            .get_music_like_state(GetMusicLikeStateInvoke { selection, music_id })
            .await
            .map_err(backend_error)?
        {
            GetMusicLikeStateReturn::Available(state) => to_value(state),
            GetMusicLikeStateReturn::Unavailable(reason) => {
                Err(backend_error(format!("like state unavailable: {reason:?}")))
            }
        },
        MusicCommand::SetLiked {
            music_id,
            liked,
            selection,
        } => match client
            .set_music_liked(SetMusicLikedInvoke {
                selection,
                music_id,
                is_liked: liked,
            })
            .await
            .map_err(backend_error)?
        {
            SetMusicLikedReturn::Applied { state, changed } => {
                let mut result = to_value(state)?;
                result["changed"] = changed.into();
                Ok(result)
            }
            SetMusicLikedReturn::Rejected(reason) => Err(backend_error(format!("like change rejected: {reason:?}"))),
        },
    }
}

fn lyrics_page(lyrics: MusicLyrics, offset: u32, limit: u32, request_id: &str) -> Result<Value, CliError> {
    if matches!(
        lyrics.status,
        LyricsStatus::PermissionDenied | LyricsStatus::Unavailable | LyricsStatus::Unsupported
    ) {
        return Err(backend_error(format!("lyrics unavailable: {:?}", lyrics.status)));
    }
    let start = offset as usize;
    let take = limit as usize + 1;
    let languages = lyrics.translation_languages();
    let lines: Vec<Value> = if lyrics.lines.is_empty() {
        lyrics
            .plain_text
            .lines()
            .skip(start)
            .take(take)
            .map(|line| json!({"text": line}))
            .collect()
    } else {
        lyrics
            .lines
            .iter()
            .skip(start)
            .take(take)
            .map(to_value)
            .collect::<Result<_, _>>()?
    };
    ResponseBudget::new(request_id)?.fit_prefix(lines.len().min(limit as usize), |count| {
        let more = count < lines.len();
        json!({
            "requested_music_id": lyrics.requested_music_id, "resolved_music_id": lyrics.resolved_music_id,
            "source_endpoint_id": lyrics.source_endpoint_id, "source": lyrics.source,
            "format": lyrics.format, "status": lyrics.status, "lines": &lines[..count],
            "translation_languages": languages,
            "has_more": more, "next_offset": more.then_some(start + count),
        })
    })
}

pub(super) async fn playlist(
    client: &InvokeClient,
    command: PlaylistCommand,
    request_id: &str,
) -> Result<Value, CliError> {
    match command {
        PlaylistCommand::Details { musiclist_id } => {
            let list = client
                .get_musiclist(GetMusiclistInvoke { id: musiclist_id })
                .await
                .map_err(backend_error)?;
            Ok(
                json!({"musiclist": list.music_list, "resolved_cover_hash": list.resolved_cover_hash,
                "can_delete": list.can_delete, "can_rename": list.can_rename}),
            )
        }
        PlaylistCommand::Create {
            name,
            description,
            note,
        } => {
            let created = client
                .create_musiclist(CreateMusiclistInvoke {
                    name,
                    description,
                    note,
                    cover_upload_path: None,
                })
                .await
                .map_err(backend_error)?;
            to_value(created.musiclist)
        }
        PlaylistCommand::Edit(fields) => {
            if fields.name.is_none() && fields.description.is_none() && fields.note.is_none() {
                return Err(invalid_argument("choose at least one playlist field"));
            }
            let id = fields.musiclist_id.clone();
            client.edit_musiclist_fields(fields).await.map_err(backend_error)?;
            Ok(json!({"musiclist_id": id}))
        }
        PlaylistCommand::Delete { musiclist_id } => {
            client
                .delete_musiclist(DeleteMusiclistInvoke {
                    musiclist_id: musiclist_id.clone(),
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"musiclist_id": musiclist_id}))
        }
        PlaylistCommand::Append {
            musiclist_id,
            music_id,
            selection,
        } => {
            client
                .append_musiclist_entry(AppendMusiclistEntryInvoke {
                    selection,
                    musiclist_id: musiclist_id.clone(),
                    music_id: music_id.clone(),
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"musiclist_id":musiclist_id,"music_id":music_id}))
        }
        PlaylistCommand::Move {
            musiclist_id,
            entry_id,
            target,
        } => {
            client
                .move_musiclist_entry(MoveMusiclistEntryInvoke {
                    musiclist_id: musiclist_id.clone(),
                    entry_id: entry_id.clone(),
                    target,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"musiclist_id":musiclist_id,"entry_id":entry_id}))
        }
        PlaylistCommand::Remove { musiclist_id, entry_id } => {
            client
                .remove_musiclist_entry(RemoveMusiclistEntryInvoke {
                    musiclist_id: musiclist_id.clone(),
                    entry_id: entry_id.clone(),
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"musiclist_id":musiclist_id,"entry_id":entry_id}))
        }
        PlaylistCommand::Share { musiclist_id, shared } => {
            client
                .update_musiclist_shared(UpdateMusiclistSharedInvoke {
                    musiclist_id: musiclist_id.clone(),
                    shared,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"musiclist_id": musiclist_id, "shared": shared}))
        }
        PlaylistCommand::Import { file_path } => {
            match client
                .create_musiclist_import_draft(CreateMusiclistImportDraftInvoke { file_path })
                .await
                .map_err(backend_error)?
            {
                CreateMusiclistImportDraftReturn::Ready {
                    draft_musiclist_id,
                    preview,
                } => Ok(json!({"status":"ready", "draft_id":draft_musiclist_id,"preview":preview})),
                CreateMusiclistImportDraftReturn::NoMatches { preview, library_empty } => {
                    Ok(json!({"status":"no_matches","preview":preview,"library_empty":library_empty}))
                }
            }
        }
        PlaylistCommand::Confirm { musiclist_id, name } => {
            let result = client
                .confirm_musiclist_import_draft(ConfirmMusiclistImportDraftInvoke {
                    musiclist_id,
                    override_name: name,
                })
                .await
                .map_err(backend_error)?;
            to_value(result.musiclist)
        }
        PlaylistCommand::Cancel { musiclist_id } => {
            client
                .cancel_musiclist_import_draft(CancelMusiclistImportDraftInvoke {
                    musiclist_id: musiclist_id.clone(),
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"draft_id":musiclist_id}))
        }
        PlaylistCommand::Export {
            musiclist_id,
            destination_directory,
        } => {
            match client
                .export_musiclist_m3u8(ExportMusiclistM3u8Invoke {
                    musiclist_id,
                    destination_directory,
                })
                .await
                .map_err(backend_error)?
            {
                ExportMusiclistM3u8Return::Success(result) => to_value(result),
                ExportMusiclistM3u8Return::Failure(reason) => Err(backend_error(format!("export failed: {reason:?}"))),
            }
        }
        PlaylistCommand::Remote { endpoint_id, page } => {
            validate_page(page.limit)?;
            let source = client
                .get_remote_shared_musiclists(GetRemoteSharedMusiclistsInvoke {
                    endpoint_id: Some(endpoint_id.clone()),
                })
                .await
                .map_err(backend_error)?
                .into_iter()
                .find(|s| s.endpoint_id == endpoint_id)
                .ok_or_else(|| backend_error("remote playlist read did not complete"))?;
            let items = source
                .items
                .map_err(|reason| backend_error(format!("remote playlists unavailable: {reason:?}")))?;
            collection_page(
                items.into_iter().map(|list| (list.music_list.id.clone(), list)),
                page,
                request_id,
                "items",
                json!({"endpoint_id":endpoint_id,"display_name":source.display_name}),
            )
        }
        PlaylistCommand::Favorite {
            endpoint_id,
            musiclist_id,
        } => {
            let result = client
                .favorite_remote_musiclist(FavoriteRemoteMusiclistInvoke {
                    endpoint_id,
                    musiclist_id,
                })
                .await
                .map_err(backend_error)?;
            // A failed initial update does not undo the saved favorite.
            let (initial, update) = match result.initial_update {
                CatalogInitialUpdate::Started(view) => ("started", Some(CatalogUpdateSummary::from(&view))),
                CatalogInitialUpdate::Existing => ("existing", None),
                CatalogInitialUpdate::StartFailed => ("start_failed", None),
            };
            Ok(json!({"musiclist_id":result.musiclist_id,"initial_update":initial,"update":update}))
        }
        PlaylistCommand::Unfavorite { musiclist_id } => {
            client
                .unfavorite_musiclist(UnfavoriteMusiclistInvoke {
                    musiclist_id: musiclist_id.clone(),
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"musiclist_id":musiclist_id}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyrics_page_keeps_word_timing_and_languages_outside_the_page() {
        let id = lianyin_share::structs::music::MusicId::new();
        let row = crate::lyrics_scrape::build_music_lyrics_row(
            id.clone(),
            lianyin_media::ParsedLyrics::from_text(
                lianyin_share::structs::lyrics::LyricsSource::Embedded,
                include_str!("../../../../media/tests/fixtures/lyrics.ttml"),
            ),
        );
        let page = lyrics_page(row.project_music_lyrics(id.clone(), id), 3, 1, "lyrics").unwrap();
        assert_eq!(page["translation_languages"], json!(["zh-Hans", "en", "ja"]));
        assert_eq!(page["lines"][0]["cues"][1]["start_ms"], 7_000);
        assert_eq!(page["lines"][0]["variants"][0]["language"], "en");
        assert_eq!(page["next_offset"], 4);
    }
}
