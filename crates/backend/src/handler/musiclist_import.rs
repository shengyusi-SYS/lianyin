use std::path::Path;

use anyhow::Result;
use lianyin_share::structs::{
    emit::{EmitSenderTrait, MusiclistChangeKind, MusiclistChangedMsg, WarningMsg},
    invoke::{
        CancelMusiclistImportDraftInvoke, CancelMusiclistImportDraftReturn, ConfirmMusiclistImportDraftInvoke,
        ConfirmMusiclistImportDraftReturn, CreateMusiclistImportDraftInvoke, CreateMusiclistImportDraftReturn,
        PrepareMusiclistImportFileReturn, ScanMusiclistImportDirectoryInvoke, ScanMusiclistImportDirectoryReturn,
    },
};
use tracing::{debug, warn};

use crate::playlist_import::{PlaylistImportError, draft};

use super::Handler;

fn confirm_import_draft_with_validated_override(
    db: &crate::db::AppDb,
    musiclist_id: &str,
    override_name: Option<&str>,
) -> Result<ConfirmMusiclistImportDraftReturn> {
    let override_name = override_name
        .map(lianyin_share::user_text::normalize_required_name)
        .transpose()?;
    draft::confirm_import_draft(db, musiclist_id, override_name.as_deref())
}

impl Handler {
    #[tracing::instrument(skip_all, fields(operation = "scan_musiclist_import_directory"))]
    pub async fn scan_musiclist_import_directory(
        &self,
        params: ScanMusiclistImportDirectoryInvoke,
    ) -> Result<ScanMusiclistImportDirectoryReturn> {
        tokio::task::spawn_blocking(move || {
            crate::playlist_import::directory::scan_directory(Path::new(&params.directory))
        })
        .await
        .map_err(|_| anyhow::anyhow!("playlist directory scan worker failed"))
    }

    #[tracing::instrument(skip_all, fields(operation = "prepare_musiclist_import_file"))]
    pub async fn prepare_musiclist_import_file(
        &self,
        params: CreateMusiclistImportDraftInvoke,
    ) -> Result<PrepareMusiclistImportFileReturn> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(
            move || match draft::create_import_draft(&db, Path::new(&params.file_path)) {
                Ok(result) => PrepareMusiclistImportFileReturn::Prepared(result),
                Err(error) => PrepareMusiclistImportFileReturn::Failed {
                    warning_key: import_warning_key(&error).into(),
                },
            },
        )
        .await
        .map_err(|_| anyhow::anyhow!("playlist import worker failed"))
    }

    #[tracing::instrument(skip_all, fields(operation = "create_musiclist_import_draft"))]
    pub async fn create_musiclist_import_draft(
        &self,
        params: CreateMusiclistImportDraftInvoke,
    ) -> Result<CreateMusiclistImportDraftReturn> {
        debug!(
            operation = "create_musiclist_import_draft",
            "Received musiclist import request"
        );
        match draft::create_import_draft(&self.db, Path::new(&params.file_path)) {
            Ok(result) => Ok(result),
            Err(error) => {
                self.emit_sender
                    .warning(WarningMsg {
                        i18n_key: import_warning_key(&error).to_string(),
                        args: Default::default(),
                    })
                    .await;
                Err(error)
            }
        }
    }

    #[tracing::instrument(skip_all, fields(operation = "confirm_musiclist_import_draft"))]
    pub async fn confirm_musiclist_import_draft(
        &self,
        params: ConfirmMusiclistImportDraftInvoke,
    ) -> Result<ConfirmMusiclistImportDraftReturn> {
        debug!(
            operation = "confirm_musiclist_import_draft",
            "Received musiclist import request"
        );
        let confirmed = confirm_import_draft_with_validated_override(
            &self.db,
            &params.musiclist_id,
            params.override_name.as_deref(),
        )?;
        // The list is already visible. A failed display lookup must not suppress invalidation.
        let musiclist_id = confirmed.musiclist.id.clone();
        let musiclist = self
            .db
            .get_music_list_display_meta(&musiclist_id)
            .unwrap_or_else(|error| {
                warn!(%error, "Confirmed import draft but failed to load display meta");
                None
            });
        self.emit_sender
            .musiclist_changed(MusiclistChangedMsg {
                kind: MusiclistChangeKind::Imported,
                musiclist_id,
                musiclist,
            })
            .await;
        Ok(confirmed)
    }

    #[tracing::instrument(skip_all, fields(operation = "cancel_musiclist_import_draft"))]
    pub async fn cancel_musiclist_import_draft(
        &self,
        params: CancelMusiclistImportDraftInvoke,
    ) -> Result<CancelMusiclistImportDraftReturn> {
        debug!(
            operation = "cancel_musiclist_import_draft",
            "Received musiclist import request"
        );
        draft::cancel_import_draft(&self.db, &params.musiclist_id)
    }
}

fn import_warning_key(error: &anyhow::Error) -> &'static str {
    match error.downcast_ref::<PlaylistImportError>() {
        Some(PlaylistImportError::FileMissing { .. }) => "musiclist-import-file-missing",
        Some(PlaylistImportError::UnsupportedFormat { .. }) => "musiclist-import-unsupported-format",
        Some(PlaylistImportError::HlsManifest { .. }) => "musiclist-import-hls-unsupported",
        Some(PlaylistImportError::TooLarge { .. }) => "musiclist-import-file-too-large",
        Some(PlaylistImportError::ParseFailed { .. }) => "musiclist-import-parse-failed",
        Some(PlaylistImportError::CandidateSnapshotChanged) => "musiclist-import-library-changed",
        None => "musiclist-import-failed",
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, sync::Arc, time::Duration};

    use anyhow::anyhow;
    use lianyin_share::structs::{
        emit::Emt,
        invoke::{
            ConfirmMusiclistImportDraftInvoke, CreateMusiclistImportDraftInvoke, CreateMusiclistImportDraftReturn, Ivk,
        },
    };
    use ractor::ActorRef;
    use serial_test::serial;
    use tempfile::TempDir;
    use tokio::sync::{mpsc, oneshot};

    use crate::{
        db::AppDb,
        device_access::DeviceAccessCoordinator,
        emit_sender::EmitSender,
        handler::{
            Handler, RemoteLibraryReadRuntime, cover_download::CoverDownloadManager, relay::RemoteStreamRelayStore,
            scrape::ScrapeScheduler,
        },
        invoke_handler::InvokeHandler,
        lifecycle::network::NetworkRuntimeCell,
        music_player::{MusicPlayerController, types::SupervisorMessage},
        pending_requests::PendingRequestStore,
        playlist_import::PlaylistImportError,
        queue_working_order::QueueWorkingOrderRuntime,
    };

    #[test]
    fn user_text_import_override_rejects_invalid_name_before_draft_lookup() {
        let temp_dir = TempDir::new().expect("import validation tempdir");
        let db = AppDb::new_for_test(temp_dir.path()).expect("import validation db");

        let error =
            super::confirm_import_draft_with_validated_override(&db, "missing-draft", Some("unsafe\u{202e}name"))
                .expect_err("invalid override must be rejected");

        assert!(
            error
                .downcast_ref::<lianyin_share::user_text::UserTextValidationError>()
                .is_some(),
            "validation must precede draft lookup"
        );
    }

    #[tokio::test]
    async fn user_text_import_handler_confirm_rejects_invalid_override_without_db_or_emit() {
        let temp_dir = TempDir::new().expect("import handler validation tempdir");
        let db = AppDb::new_for_test(temp_dir.path()).expect("import handler validation db");
        let (emt_tx, mut emt_rx) = mpsc::unbounded_channel();
        let emit_sender = Arc::new(EmitSender { emt_tx });
        let music_player_controller = MusicPlayerController::new().await.unwrap();
        music_player_controller
            .set_emit_sender(emit_sender.clone())
            .await
            .unwrap();
        let handler = Handler::new(
            db.clone(),
            None,
            NetworkRuntimeCell::disabled(),
            "musiclist-import-validation-handler".to_string(),
            0,
            emit_sender.clone(),
            music_player_controller.clone(),
            QueueWorkingOrderRuntime::new(),
            Arc::new(DeviceAccessCoordinator::new()),
            RemoteStreamRelayStore::new(),
            PendingRequestStore::new(),
            ScrapeScheduler::disabled_for_tests(db.clone(), emit_sender.clone()),
            Arc::new(CoverDownloadManager::new(emit_sender)),
            RemoteLibraryReadRuntime::default(),
            crate::handler::new_lyrics_auth_epoch_runtime(),
        );
        let before = db.get_collections().unwrap();

        let error = handler
            .confirm_musiclist_import_draft(ConfirmMusiclistImportDraftInvoke {
                musiclist_id: "missing-draft".to_string(),
                override_name: Some("unsafe\u{202e}name".to_string()),
            })
            .await
            .expect_err("invalid override must fail at Handler boundary");

        assert!(
            error
                .downcast_ref::<lianyin_share::user_text::UserTextValidationError>()
                .is_some()
        );
        assert_eq!(db.get_collections().unwrap(), before);
        assert!(emt_rx.try_recv().is_err());
        music_player_controller.shutdown().await.unwrap();
        if let Some(supervisor) = ActorRef::<SupervisorMessage>::where_is("music_player_supervisor".to_string()) {
            supervisor
                .stop_and_wait(None, Some(Duration::from_secs(2)))
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    // `music_player_supervisor` is registered under a fixed process-global name. TempDir/runtime
    // isolation cannot separate that registry; nextest's default process-per-test boundary does,
    // while `serial` prevents accidental same-process module concurrency. The fixture uses only
    // hermetic localhost state, no external device/network, so it remains a default T2 (not heavy).
    #[serial]
    async fn musiclist_import_handler_invoke_returns_no_matches_without_warning_emit() {
        let temp_dir = TempDir::new().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let playlist_path = temp_dir.path().join("no-match.m3u");
        fs::write(&playlist_path, b"missing.flac\n").unwrap();
        let (emt_tx, mut emt_rx) = mpsc::unbounded_channel();
        let emit_sender = Arc::new(EmitSender { emt_tx });
        let music_player_controller = MusicPlayerController::new().await.unwrap();
        music_player_controller
            .set_emit_sender(emit_sender.clone())
            .await
            .unwrap();
        let handler = Arc::new(Handler::new(
            db.clone(),
            None,
            NetworkRuntimeCell::disabled(),
            "musiclist-import-handler-test".to_string(),
            0,
            emit_sender.clone(),
            music_player_controller.clone(),
            QueueWorkingOrderRuntime::new(),
            Arc::new(DeviceAccessCoordinator::new()),
            RemoteStreamRelayStore::new(),
            PendingRequestStore::new(),
            ScrapeScheduler::disabled_for_tests(db, emit_sender.clone()),
            Arc::new(CoverDownloadManager::new(emit_sender.clone())),
            RemoteLibraryReadRuntime::default(),
            crate::handler::new_lyrics_auth_epoch_runtime(),
        ));
        let (ivk_tx, ivk_rx) = mpsc::channel(1);
        let invoke_task = tokio::spawn(InvokeHandler::run_for_test(ivk_rx, handler));
        let (reply_tx, reply_rx) = oneshot::channel();
        ivk_tx
            .send(Ivk::CreateMusiclistImportDraft(
                reply_tx,
                CreateMusiclistImportDraftInvoke {
                    file_path: playlist_path.to_string_lossy().into_owned(),
                },
            ))
            .await
            .unwrap();

        assert!(matches!(
            reply_rx.await.unwrap().unwrap(),
            CreateMusiclistImportDraftReturn::NoMatches {
                library_empty: true,
                ..
            }
        ));
        while let Ok(message) = emt_rx.try_recv() {
            assert!(!matches!(message, Emt::Warning(_)), "NoMatches must not emit warning");
        }

        drop(ivk_tx);
        invoke_task.await.unwrap();
        music_player_controller.shutdown().await.unwrap();
        if let Some(supervisor) = ActorRef::<SupervisorMessage>::where_is("music_player_supervisor".to_string()) {
            supervisor
                .stop_and_wait(None, Some(Duration::from_secs(2)))
                .await
                .unwrap();
        }
    }

    #[test]
    fn musiclist_import_handler_maps_typed_errors_without_zero_match_warning() {
        let path = PathBuf::from("/tmp/demo.m3u");

        assert_eq!(
            super::import_warning_key(&PlaylistImportError::FileMissing { path: path.clone() }.into()),
            "musiclist-import-file-missing"
        );
        assert_eq!(
            super::import_warning_key(&PlaylistImportError::UnsupportedFormat { path: path.clone() }.into()),
            "musiclist-import-unsupported-format"
        );
        assert_eq!(
            super::import_warning_key(&PlaylistImportError::HlsManifest { path: path.clone() }.into()),
            "musiclist-import-hls-unsupported"
        );
        assert_eq!(
            super::import_warning_key(
                &PlaylistImportError::TooLarge {
                    path: path.clone(),
                    size: 9,
                    max_bytes: 8,
                }
                .into()
            ),
            "musiclist-import-file-too-large"
        );
        assert_eq!(
            super::import_warning_key(
                &PlaylistImportError::ParseFailed {
                    path: path.clone(),
                    reason: "bad utf8".into(),
                }
                .into()
            ),
            "musiclist-import-parse-failed"
        );
        assert_eq!(
            super::import_warning_key(&PlaylistImportError::CandidateSnapshotChanged.into()),
            "musiclist-import-library-changed"
        );
        assert_eq!(
            super::import_warning_key(&anyhow!("unexpected")),
            "musiclist-import-failed"
        );
    }
}
