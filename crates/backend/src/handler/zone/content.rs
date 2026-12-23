//! Explicit Queue content transfer. Display subscriptions do not import sources.
use super::*;
use lianyin_share::structs::zone_control::*;

impl Handler {
    /// Capture the complete visible order through the existing versioned window
    /// and exact-content reads. A later page cannot silently mix Queue revisions.
    pub(crate) async fn collect_zone_queue_content(
        &self,
        queue: ZoneQueueRef,
        mut expected_version: Option<ZoneQueueReadVersion>,
    ) -> Result<ZoneQueueContent> {
        let member = if self.media_is_local(&queue.target) {
            self.media_scope(None, &queue.target, &queue.queue_id)?;
            None
        } else {
            Some(self.media_joined_member(&queue.target)?)
        };
        let mut offset = 0u32;
        let mut entry_ids = Vec::new();
        let mut entries = Vec::new();
        let mut summaries = std::collections::HashMap::new();
        let version = loop {
            let page = self
                .get_zone_queue_window(lianyin_share::structs::invoke::GetZoneQueueWindowInvoke {
                    after_entry_id: None,
                    target: queue.target.clone(),
                    queue_id: queue.queue_id.clone(),
                    offset,
                    limit: 256,
                    expected_version: expected_version.clone(),
                })
                .await?;
            let count = u32::try_from(page.items.len())?;
            if count > 0 {
                let ids = page.items.into_iter().map(|entry| entry.entry_id).collect::<Vec<_>>();
                let content = self
                    .zone_queue_content(ZoneQueueContentRequest {
                        queue: queue.clone(),
                        read: ZoneQueueContentRead::Entries { entry_ids: ids },
                        expected_version: Some(page.version.clone()),
                    })
                    .await?;
                entry_ids.extend(content.entry_ids);
                entries.extend(content.submission.entries);
                for summary in content.submission.summaries {
                    summaries.insert(summary.requested_music_id.clone(), summary);
                }
            }
            if !page.has_more {
                break page.version;
            }
            anyhow::ensure!(count > 0, ZoneAccessError::InvalidRequest);
            offset = offset.checked_add(count).ok_or(ZoneAccessError::InvalidRequest)?;
            expected_version = Some(page.version);
        };
        if let Some(member) = member {
            self.db
                .with_zone_playback_membership(&queue.target, member, || Ok(()))?;
        }
        let requested = crate::handler::remote_music::unique_music_ids_preserving_order(
            &entries.iter().map(|entry| entry.music_id.clone()).collect::<Vec<_>>(),
        );
        let summaries = requested
            .into_iter()
            .map(|id| {
                summaries
                    .remove(&id)
                    .ok_or_else(|| anyhow::anyhow!(ZoneAccessError::InvalidRequest))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(ZoneQueueContent {
            queue,
            entry_ids,
            version,
            submission: ZoneQueueSubmission { summaries, entries },
            copy_state: None,
        })
    }

    pub(crate) async fn zone_queue_content(&self, request: ZoneQueueContentRequest) -> Result<ZoneQueueContent> {
        if self.media_is_local(&request.queue.target) {
            return self.read_zone_queue_content(None, request);
        }
        let member = self.media_joined_member(&request.queue.target)?;
        let content = self
            .endpoint_or_err()?
            .request_api()
            .zone_queue_content(request.clone())
            .await?;
        self.db
            .with_zone_playback_membership(&request.queue.target, member, || Ok(()))?;
        anyhow::ensure!(
            content.queue == request.queue && content.submission.entries.len() == content.entry_ids.len(),
            ZoneAccessError::InvalidRequest
        );
        match &request.read {
            ZoneQueueContentRead::Entries { entry_ids } => anyhow::ensure!(
                content.entry_ids == *entry_ids && content.copy_state.is_none(),
                ZoneAccessError::InvalidRequest
            ),
            ZoneQueueContentRead::CopySnapshot => anyhow::ensure!(
                content
                    .copy_state
                    .as_ref()
                    .is_some_and(|state| state.entry_ids == content.entry_ids
                        && (state.cover.is_empty() || lianyin_share::is_valid_cover_hash(&state.cover))),
                ZoneAccessError::InvalidRequest
            ),
        }
        anyhow::ensure!(
            request
                .expected_version
                .as_ref()
                .is_none_or(|version| version == &content.version),
            ZoneAccessError::StaleRevision
        );
        Ok(content)
    }

    pub(crate) fn read_zone_queue_content(
        &self,
        client: Option<EndpointId>,
        request: ZoneQueueContentRequest,
    ) -> Result<ZoneQueueContent> {
        let member = self.media_scope(client, &request.queue.target, &request.queue.queue_id)?;
        // Stable entry IDs and their bindings come from one SQL snapshot. Later
        // metadata adoption may update titles, but cannot substitute occurrences.
        let snapshot = self.db.read_queue_submission_entries(&request)?;
        let version = snapshot.version;
        let submission = self.prepare_zone_queue_submission(snapshot.entries)?;
        self.db
            .query_zone_queue_window(&request.queue.queue_id, 0, 0, Some(&version))?;
        anyhow::ensure!(
            self.media_scope(client, &request.queue.target, &request.queue.queue_id)? == member,
            ZoneAccessError::NotMember
        );
        Ok(ZoneQueueContent {
            queue: request.queue,
            entry_ids: snapshot.entry_ids,
            version,
            submission,
            copy_state: snapshot.copy_state,
        })
    }
}
