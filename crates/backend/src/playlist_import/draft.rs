use std::path::Path;

use anyhow::Result;
use lianyin_share::structs::{
    invoke::{
        CancelMusiclistImportDraftReturn, ConfirmMusiclistImportDraftReturn, CreateMusiclistImportDraftReturn,
        PlaylistImportPreview, PlaylistImportWarning,
    },
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
};
use uuid::Uuid;

use crate::{
    db::{AppDb, PlaylistImportDraftCommitOutcome},
    playlist_import::{PlaylistImportError, matcher::match_playlist, parser::parse_playlist_file},
};

pub(crate) fn create_import_draft(db: &AppDb, file_path: &Path) -> Result<CreateMusiclistImportDraftReturn> {
    let parsed = parse_playlist_file(file_path)?;
    let candidate_snapshot = db.get_playlist_import_candidate_snapshot()?;
    let matched = match_playlist(&parsed, &candidate_snapshot.candidates);

    let suggested_name = parsed
        .suggested_name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| file_path.file_stem().map(|stem| stem.to_string_lossy().to_string()))
        .or_else(|| file_path.file_name().map(|name| name.to_string_lossy().to_string()))
        .unwrap_or_else(|| file_path.to_string_lossy().to_string());

    let preview = PlaylistImportPreview {
        detected_format: parsed.format,
        suggested_name: suggested_name.clone(),
        total_entries: matched.total_entries,
        matched_entries: matched.matched_entries,
        title_matched_entries: matched.title_matched_entries,
        duplicate_entries: matched.duplicate_entries,
        remote_url_entries: matched.remote_url_entries,
        invalid_entries: matched.invalid_entries,
        skipped_entries: matched.skipped_entries,
        skip_breakdown: matched.skip_breakdown,
        skipped_samples: matched.skipped_samples,
        warnings: Vec::<PlaylistImportWarning>::new(),
    };
    preview.assert_count_invariants();
    if matched.matched_music_ids.is_empty() {
        return Ok(CreateMusiclistImportDraftReturn::NoMatches {
            preview,
            library_empty: candidate_snapshot.candidates.is_empty(),
        });
    }

    let draft = MusicList {
        id: Uuid::now_v7().to_string(),
        kind: ListKind::Collection,
        name: suggested_name.clone(),
        description: String::new(),
        note: String::new(),
        cover: String::new(),
        creator: String::new(),
        source_type: SourceType::Explicit,
        source_filter: None,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        baseline_revision: 0,
        shared: false,
        source_mode: None,
        source_data: None,
        music_count: matched.matched_music_ids.len() as i64,
        is_visible: false,
    };
    if db.create_import_draft_if_candidates_unchanged(&draft, &matched.matched_music_ids, &candidate_snapshot)?
        == PlaylistImportDraftCommitOutcome::CandidateSnapshotChanged
    {
        return Err(PlaylistImportError::CandidateSnapshotChanged.into());
    }
    Ok(CreateMusiclistImportDraftReturn::Ready {
        draft_musiclist_id: draft.id,
        preview,
    })
}

pub(crate) fn confirm_import_draft(
    db: &AppDb,
    musiclist_id: &str,
    override_name: Option<&str>,
) -> Result<ConfirmMusiclistImportDraftReturn> {
    let musiclist = db.confirm_import_draft(musiclist_id, override_name)?;
    Ok(ConfirmMusiclistImportDraftReturn { musiclist })
}

pub(crate) fn cancel_import_draft(db: &AppDb, musiclist_id: &str) -> Result<CancelMusiclistImportDraftReturn> {
    db.cancel_import_draft(musiclist_id)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use lianyin_share::structs::{
        music::Music,
        music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    };
    use tempfile::TempDir;

    use super::*;

    fn temp_db() -> (AppDb, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        (db, temp_dir)
    }

    fn import_draft(id: &str, name: &str, visible: bool) -> MusicList {
        MusicList {
            id: id.to_string(),
            kind: ListKind::Collection,
            name: name.to_string(),
            description: String::new(),
            note: String::new(),
            cover: String::new(),
            creator: String::new(),
            source_type: SourceType::Explicit,
            source_filter: None,
            sort_by: SortField::SortOrder,
            sort_order: SortOrder::Asc,
            baseline_revision: 0,
            shared: false,
            source_mode: None,
            source_data: None,
            music_count: 0,
            is_visible: visible,
        }
    }

    #[test]
    fn musiclist_import_draft_no_matches_succeeds_without_persisting_hidden_draft() {
        let (db, temp_dir) = temp_db();
        let playlist_path = temp_dir.path().join("empty-match.m3u");
        fs::write(&playlist_path, b"missing.mp3\n").unwrap();

        let result = create_import_draft(&db, &playlist_path).unwrap();
        assert!(matches!(
            result,
            CreateMusiclistImportDraftReturn::NoMatches {
                library_empty: true,
                ..
            }
        ));

        assert_eq!(db.cleanup_hidden_musiclist_drafts().unwrap(), 0);
    }

    #[test]
    // T2: the real path matcher and snapshot recheck must persist the selected
    // content identity and duplicate entries through the production draft API.
    // A SQL candidate assertion cannot prove this cross-module handoff.
    fn musiclist_import_draft_ready_and_nonempty_no_match_share_snapshot_semantics() {
        let (db, temp_dir) = temp_db();
        let track_path = temp_dir.path().join("first.flac");
        fs::write(&track_path, b"track").unwrap();
        let track_id: lianyin_share::structs::music::MusicId = uuid::Uuid::from_u128(1).into();
        let mut track = Music::default();
        track.meta.id = track_id.clone();
        track.meta.title = "Track title".into();
        track.private.local_path = track_path.to_string_lossy().into_owned();
        let other_path = temp_dir.path().join("other.flac");
        fs::copy(&track_path, &other_path).unwrap();
        let mut other = track.clone();
        other.meta.id = uuid::Uuid::from_u128(2).into();
        other.private.local_path = other_path.to_string_lossy().into_owned();
        let key =
            lianyin_share::structs::resource::FileContentKey::from_blake3_hex(blake3::hash(b"track").to_hex().as_str())
                .unwrap();
        for (music, path) in [(track, &track_path), (other, &other_path)] {
            let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(path).unwrap()).unwrap();
            let observation = db.observe_local_resources(&[(music, version)]).unwrap()[0];
            db.confirm_resource_content(observation, &key).unwrap();
        }

        let missing_playlist = temp_dir.path().join("missing.m3u");
        fs::write(&missing_playlist, b"missing.flac\n").unwrap();
        assert!(matches!(
            create_import_draft(&db, &missing_playlist).unwrap(),
            CreateMusiclistImportDraftReturn::NoMatches {
                library_empty: false,
                ..
            }
        ));

        // The canonical row's preferred path can disappear while another
        // confirmed copy still makes this title available for import.
        fs::remove_file(&track_path).unwrap();
        let ready_playlist = temp_dir.path().join("ready.m3u");
        fs::write(&ready_playlist, b"other.flac\nother.flac\nTrack title\n").unwrap();
        let CreateMusiclistImportDraftReturn::Ready {
            draft_musiclist_id,
            preview,
        } = create_import_draft(&db, &ready_playlist).unwrap()
        else {
            panic!("expected ready import draft");
        };
        assert_eq!((preview.matched_entries, preview.duplicate_entries), (3, 2));
        assert_eq!(
            db.get_list_music_ids(&draft_musiclist_id).unwrap(),
            vec![track_id.clone(), track_id.clone(), track_id]
        );
        let entries = db.get_list_entry_ids(&draft_musiclist_id).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries.iter().collect::<std::collections::HashSet<_>>().len(), 3);
        assert_eq!(db.cleanup_hidden_musiclist_drafts().unwrap(), 1);
    }

    #[test]
    fn confirm_import_draft_rejects_visible_musiclist() {
        let (db, _temp_dir) = temp_db();
        let visible = import_draft("visible-list", "visible", true);
        db.create_music_list(&visible).unwrap();

        let err = confirm_import_draft(&db, &visible.id, Some("renamed")).unwrap_err();
        assert!(err.to_string().contains("Hidden import draft not found"));
    }

    #[test]
    fn confirm_import_draft_cannot_run_twice() {
        let (db, _temp_dir) = temp_db();
        let draft = import_draft("draft-twice", "draft", false);
        db.create_music_list_tx(&draft, &[]).unwrap();

        let confirmed = confirm_import_draft(&db, &draft.id, Some("confirmed")).unwrap();
        assert_eq!(confirmed.musiclist.name, "confirmed");
        let err = confirm_import_draft(&db, &draft.id, Some("second")).unwrap_err();
        assert!(err.to_string().contains("Hidden import draft not found"));
    }

    #[test]
    fn cancel_import_draft_not_found_errors() {
        let (db, _temp_dir) = temp_db();

        let err = cancel_import_draft(&db, "missing-draft").unwrap_err();
        assert!(err.to_string().contains("Hidden import draft not found"));
    }
}
