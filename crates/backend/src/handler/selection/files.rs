//! File details, cache playback and OS file associations produce the same exact-file entries.
//! Only the latter admits new locations. Neither paths nor folder access cross the Zone boundary.
mod opened;

use super::{Handler, PlayResourceFileInvoke, SelectionInput, audio::QueueRows};
use crate::db::ObservedAudioFile;
use anyhow::Result;
use lianyin_share::structs::{
    emit::{EmitSenderTrait, WarningMsg},
    invoke::{PlaybackAuthorityGuard, ResourceFileTarget},
    music::MusicId,
    sharing::RemoteSource,
    zone_control::{ZoneAccessError, ZoneQueueSource, ZoneQueueSubmission, ZoneQueueSubmissionEntry, ZoneSelectedFile},
};
use opened::{Item, OpenedBatch};

#[derive(Clone)]
pub(in crate::handler) struct FileSelection {
    pub(super) guard: PlaybackAuthorityGuard,
    name: String,
    source: ZoneQueueSource,
    content: FileContent,
}

#[derive(Clone)]
enum FileContent {
    Exact(Box<ZoneQueueSubmissionEntry>),
    Opened(OpenedBatch),
}

impl Handler {
    pub(in crate::handler) async fn prepare_file_selection(
        &self,
        params: PlayResourceFileInvoke,
    ) -> Result<SelectionInput> {
        let source = crate::db::queue_source::file_source(self.local_endpoint_id().parse()?, &params.file)?;
        let mut name = params.queue_name;
        let content = match params.file {
            ResourceFileTarget::Opened(request) => {
                self.db.with_current_playback_selection(&params.guard, || Ok(()))?;
                // Checking a mounted path may wait. A newer transport input must
                // remain actionable and retains its original ordering advantage.
                self.music_player_controller.finish_dispatch_admission();
                let db = self.db.clone();
                let mut batch = tokio::task::spawn_blocking(move || OpenedBatch::inspect(&db, request)).await??;
                name = batch.name.take().unwrap_or(name);
                FileContent::Opened(batch)
            }
            ResourceFileTarget::Cache(file) => {
                let id = self.db.verify_cached_audio(&file)?;
                let member = self.selected_member(&id, params.selection.as_ref())?;
                let entry = file_entry(id, member, ZoneSelectedFile::Content(file.content_key));
                FileContent::Exact(Box::new(entry))
            }
            ResourceFileTarget::Library {
                original_id,
                observation,
            } => {
                let candidate = self
                    .db
                    .resolve_music_resources(&original_id)?
                    .into_iter()
                    .find(|c| c.observation == Some(observation))
                    .ok_or(ZoneAccessError::StaleRevision)?;
                let member = self.selected_member(&original_id, params.selection.as_ref())?;
                let entry = self.observed_file_entry(
                    &ObservedAudioFile {
                        music_id: original_id,
                        observation,
                        content_key: candidate.content_key,
                    },
                    member,
                )?;
                FileContent::Exact(Box::new(entry))
            }
        };
        Ok(SelectionInput::File(FileSelection {
            guard: params.guard,
            name,
            source,
            content,
        }))
    }

    pub(super) async fn file_selection_content(
        &self,
        selection: FileSelection,
    ) -> Result<(String, ZoneQueueSubmission, usize, ZoneQueueSource)> {
        let content = match selection.content {
            FileContent::Exact(entry) => self.prepare_zone_queue_submission(vec![*entry])?,
            FileContent::Opened(batch) => self.opened_file_content(batch).await?,
        };
        Ok((selection.name, content, 0, selection.source))
    }

    async fn opened_file_content(&self, batch: OpenedBatch) -> Result<ZoneQueueSubmission> {
        let (observed, changed) = if batch.files.is_empty() {
            (Vec::new(), false)
        } else {
            let db = self.db.clone();
            tokio::task::spawn_blocking(move || db.observe_opened_files(batch.files)).await??
        };
        if changed {
            self.scrape_scheduler.notify_new_pending();
            self.publish_retention_scope_changes().await?;
        }
        if batch.skipped > 0 {
            self.emit_sender
                .warning(WarningMsg {
                    i18n_key: "opened-files-skipped".into(),
                    args: [("count".into(), batch.skipped.to_string())].into(),
                })
                .await;
        }
        let mut rows = QueueRows::default();
        rows.content.entries.reserve(batch.items.len());
        for item in batch.items {
            match item {
                Item::File(index) => rows
                    .content
                    .entries
                    .push(self.observed_file_entry(&observed[index], None)?),
                Item::Link(url, hint) => rows.push_link(url, hint.as_deref()),
            }
        }
        if observed.is_empty() {
            return Ok(rows.content);
        }
        self.prepare_zone_queue_submission_with_summaries(rows.content.entries, rows.content.summaries)
    }

    fn observed_file_entry(&self, file: &ObservedAudioFile, member: Option<i64>) -> Result<ZoneQueueSubmissionEntry> {
        let selected = if let Some(key) = &file.content_key {
            ZoneSelectedFile::Content(key.clone())
        } else {
            let version = file.observation.file_version;
            anyhow::ensure!(
                version.modified_ns.is_some_and(|ns| ns > 0),
                ZoneAccessError::StaleRevision
            );
            ZoneSelectedFile::Instance {
                source: RemoteSource {
                    endpoint_id: self.local_endpoint_id().to_string(),
                    remote_id: file.music_id.clone(),
                },
                instance_id: file.observation.instance_id,
                version,
            }
        };
        Ok(file_entry(file.music_id.clone(), member, selected))
    }
}

fn file_entry(music: MusicId, member: Option<i64>, file: ZoneSelectedFile) -> ZoneQueueSubmissionEntry {
    let mut entry = ZoneQueueSubmissionEntry::track(music, member);
    entry.file = Some(file);
    entry
}
