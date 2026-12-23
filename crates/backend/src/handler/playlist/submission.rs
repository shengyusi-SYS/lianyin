//! Package resolved content once at its submitting client. The host adopts the
//! attached summaries inside the Queue transaction; it need not read B first.
use super::*;
use crate::db::ZoneQueueSourceMusic;
use anyhow::Context;
use lianyin_share::structs::{
    music::MusicListEntryId,
    request::SharedMusicSummary,
    resource::{ResourceLocator, ResourceReadConstraint},
    sharing::RemoteSource,
    zone_control::{
        ZoneAccessError, ZoneCommandError, ZoneQueueContent, ZoneQueueContentRead, ZoneQueueContentRequest,
        ZoneQueueCopyState, ZoneQueueDirectCandidate, ZoneQueueDirectCandidateKind, ZoneQueueReadVersion, ZoneQueueRef,
        ZoneQueueSourceReference, ZoneQueueSubmission, ZoneQueueSubmissionEntry,
    },
};

#[cfg(not(feature = "local-preview"))]
impl Handler {
    /// Called only after a successful remote commit; never gates or mutates it.
    pub(crate) fn zone_source_sharing_hint(
        &self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
        music_ids: &[MusicId],
    ) -> Option<lianyin_share::structs::zone_control::ZoneSourceSharingHint> {
        use lianyin_share::structs::{permission::Permissions, zone_control::ZoneSourceSharingHint};
        if target.host_endpoint_id.to_string() == self.local_endpoint_id() || music_ids.is_empty() {
            return None;
        }
        let peer = self.db.get_peers().ok().and_then(|peers| {
            peers
                .into_iter()
                .find(|peer| peer.public_key == target.host_endpoint_id)
        });
        let missing_permissions = peer
            .as_ref()
            .zip(self.db.get_network_policy().ok().as_ref())
            .is_some_and(|(peer, policy)| {
                !peer
                    .relationship_facts(policy)
                    .effective_outbound_permissions
                    .contains(Permissions::LIB_READ_META | Permissions::LIB_STREAM_AUDIO)
            });
        let unshared_music_count = self
            .db
            .public_exact_music_qualification(music_ids)
            .ok()
            .map(|qualification| qualification.values().filter(|public| !**public).count())
            .unwrap_or(0);
        if !missing_permissions && unshared_music_count == 0 {
            return None;
        }
        Some(ZoneSourceSharingHint {
            target: target.clone(),
            host_name: peer
                .map(|peer| peer.display_name)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| target.host_endpoint_id.to_string().chars().take(10).collect()),
            missing_permissions,
            unshared_music_count,
        })
    }

    pub(super) fn direct_submission_music_ids(content: &ZoneQueueSubmission) -> Vec<MusicId> {
        content
            .entries
            .iter()
            .filter(|entry| !entry.direct_candidates.is_empty())
            .map(|entry| entry.music_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    }
}

impl Handler {
    /// Both a plain copy and a playback transfer preserve the snapshot's
    /// occurrence identities until the receiver assigns its own.
    pub(super) async fn queue_copy_snapshot(
        &self,
        queue: ZoneQueueRef,
        expected_version: Option<ZoneQueueReadVersion>,
    ) -> Result<(ZoneQueueContent, ZoneQueueCopyState)> {
        let mut content = self
            .zone_queue_content(ZoneQueueContentRequest {
                queue,
                read: ZoneQueueContentRead::CopySnapshot,
                expected_version,
            })
            .await?;
        let state = content.copy_state.take().ok_or(ZoneAccessError::InvalidRequest)?;
        Ok((content, state))
    }

    /// The caller supplies source identity and the chosen occurrence explicitly.
    /// None chooses the first occurrence; a resume choice must be supplied by ID.
    pub(crate) async fn collect_queue_selection_content(
        &self,
        name: String,
        queue: ZoneQueueRef,
        expected_version: Option<ZoneQueueReadVersion>,
        selected_entry: Option<MusicListEntryId>,
    ) -> Result<(String, ZoneQueueSubmission, usize)> {
        let content = self.collect_zone_queue_content(queue, expected_version).await?;
        anyhow::ensure!(!content.entry_ids.is_empty(), ZoneAccessError::InvalidRequest);
        let selected_index = selected_entry
            .as_ref()
            .map(|id| {
                content
                    .entry_ids
                    .iter()
                    .position(|entry| entry == id)
                    .ok_or_else(|| anyhow::anyhow!(ZoneCommandError::StaleEntry))
            })
            .transpose()?
            .unwrap_or(0);
        let submission = self.prepare_zone_queue_content(content).await?;
        anyhow::ensure!(
            selected_index < submission.entries.len(),
            ZoneAccessError::InvalidRequest
        );
        Ok((name, submission, selected_index))
    }

    #[cfg(test)]
    pub(crate) fn prepare_zone_music_ids(&self, music_ids: &[MusicId]) -> Result<ZoneQueueSubmission> {
        self.prepare_zone_tracks(music_ids.iter().cloned().map(Into::into).collect())
    }

    pub(crate) fn prepare_zone_tracks(
        &self,
        tracks: Vec<lianyin_share::structs::music::CatalogTrackRef>,
    ) -> Result<ZoneQueueSubmission> {
        self.prepare_zone_queue_submission(crate::db::queue_source::track_submission(tracks).entries)
    }

    pub(crate) async fn prepare_zone_queue_content(
        &self,
        content: lianyin_share::structs::zone_control::ZoneQueueContent,
    ) -> Result<ZoneQueueSubmission> {
        let host = content.queue.target.host_endpoint_id.to_string();
        if host == self.local_endpoint_id() {
            return self.prepare_zone_queue_submission(content.submission.entries);
        }
        let requested = crate::handler::remote_music::unique_music_ids_preserving_order(
            &content
                .submission
                .entries
                .iter()
                .filter(|entry| entry.audio_source.is_none())
                .map(|entry| entry.music_id.clone())
                .collect::<Vec<_>>(),
        );
        let summaries = crate::handler::remote_music::map_complete_summaries(
            &requested,
            &content
                .submission
                .summaries
                .iter()
                .filter(|summary| requested.contains(&summary.requested_music_id))
                .cloned()
                .collect::<Vec<_>>(),
        )?;
        let inputs = crate::handler::remote_music::bind_summaries(&requested, &summaries);
        let mut entries = content.submission.entries;
        let localized = self
            .db
            .localize_queue_submission_summaries(&host, &inputs, &mut entries)?;
        anyhow::ensure!(
            localized.local_music_ids.len() == inputs.len(),
            "queue content identity mapping incomplete"
        );
        let local_ids = requested
            .iter()
            .zip(&localized.local_music_ids)
            .collect::<HashMap<_, _>>();
        for entry in entries.iter_mut().filter(|entry| entry.audio_source.is_none()) {
            // The exporting host's direct resources remain original references;
            // only this submitting client's actual resources become B candidates.
            let source = RemoteSource {
                endpoint_id: host.clone(),
                remote_id: entry.music_id.clone(),
            };
            entry
                .original_sources
                .extend(
                    entry
                        .direct_candidates
                        .drain(..)
                        .map(|candidate| ZoneQueueSourceReference {
                            source: source.clone(),
                            resource: candidate.resource,
                        }),
                );
            entry.music_id = (*local_ids
                .get(&entry.music_id)
                .context("queue content identity missing")?)
            .clone();
        }
        if !localized.updated_metas.is_empty() || !localized.identity_redirects.is_empty() {
            self.scrape_scheduler
                .publish_metadata_updated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                    metas: localized.updated_metas,
                    redirects: localized.identity_redirects,
                    ..Default::default()
                })
                .await;
        }
        self.prepare_zone_queue_submission_with_summaries(entries, &content.submission.summaries)
    }

    pub(crate) fn prepare_zone_queue_submission(
        &self,
        entries: Vec<ZoneQueueSubmissionEntry>,
    ) -> Result<ZoneQueueSubmission> {
        self.prepare_zone_queue_submission_with_summaries(entries, &[])
    }

    fn prepare_zone_queue_submission_with_summaries(
        &self,
        mut entries: Vec<ZoneQueueSubmissionEntry>,
        supplied: &[SharedMusicSummary],
    ) -> Result<ZoneQueueSubmission> {
        let supplied_audio_ids = entries
            .iter()
            .filter(|entry| entry.audio_source.is_some())
            .map(|entry| &entry.music_id)
            .collect::<HashSet<_>>();
        let mut summaries = supplied
            .iter()
            .filter(|s| supplied_audio_ids.contains(&s.requested_music_id))
            .cloned()
            .collect::<Vec<_>>();
        // Direct addresses may carry an upstream description. Submitting the
        // address doesn't publish the upstream's directory or its decisions.
        for summary in &mut summaries {
            summary.meta.set_shared_position_sources(Vec::new());
            if let Some(metadata) = &mut summary.catalog_metadata {
                metadata.meta = summary.meta.clone();
            }
        }
        let supplied_ids = summaries
            .iter()
            .map(|s| s.requested_music_id.clone())
            .collect::<HashSet<_>>();
        let requested = crate::handler::remote_music::unique_music_ids_preserving_order(
            &entries
                .iter()
                .filter(|entry| !supplied_ids.contains(&entry.music_id))
                .map(|entry| entry.music_id.clone())
                .collect::<Vec<_>>(),
        );
        let mut sources = HashMap::new();
        for batch in requested.chunks(200) {
            for ZoneQueueSourceMusic {
                requested_music_id,
                meta,
                candidates,
                origins,
            } in self.db.read_zone_queue_source_music(batch)?
            {
                let mut direct = Vec::new();
                let mut originals = Vec::new();
                for candidate in candidates {
                    if candidate.retention == Some(lianyin_share::structs::resource::ResourceRetention::Cache) {
                        continue;
                    }
                    // The instance is a durable reference. Its current observed
                    // version/hash is rechecked by the existing reader per attempt.
                    let resource = ResourceReadConstraint {
                        content_key: candidate.required_content_key,
                        ..Default::default()
                    };
                    match candidate.locator {
                        ResourceLocator::LocalFile { .. } => {
                            if let Some(observation) = candidate.observation {
                                direct.push(ZoneQueueDirectCandidate {
                                    kind: ZoneQueueDirectCandidateKind::File,
                                    resource: ResourceReadConstraint {
                                        instance_id: Some(observation.instance_id),
                                        ..resource
                                    },
                                });
                            }
                        }
                        ResourceLocator::External { instance_id, .. } => direct.push(ZoneQueueDirectCandidate {
                            kind: ZoneQueueDirectCandidateKind::External,
                            resource: ResourceReadConstraint {
                                instance_id: Some(instance_id),
                                ..resource
                            },
                        }),
                        ResourceLocator::PeerMusic { endpoint_id, music_id } => {
                            originals.push(ZoneQueueSourceReference {
                                source: RemoteSource {
                                    endpoint_id,
                                    remote_id: music_id,
                                },
                                resource,
                            })
                        }
                    }
                }
                summaries.push(SharedMusicSummary {
                    requested_music_id: requested_music_id.clone(),
                    resolved_music_id: meta.id.clone(),
                    meta,
                    catalog_metadata: None,
                    known_empty_groups: Vec::new(),
                });
                sources.insert(requested_music_id, (direct, originals, origins));
            }
        }
        for entry in &mut entries {
            // Rebuild this device's offers from the same read snapshot. A saved
            // occurrence may also refer to a previously supplied local instance.
            if entry.audio_source.is_none() {
                let (direct, originals, origins) = sources
                    .get(&entry.music_id)
                    .context("submission source mapping missing")?;
                entry.origin = entry.local_member_id.and_then(|id| origins.get(&id).cloned());
                entry.direct_candidates.clone_from(direct);
                entry.original_sources.extend(originals.iter().cloned());
            } else {
                entry.direct_candidates.clear();
            }
            let mut seen = HashSet::new();
            entry.original_sources.retain_mut(|reference| {
                if reference.source.endpoint_id == self.local_endpoint_id()
                    && let Some(instance) = reference.resource.instance_id
                    && !entry
                        .direct_candidates
                        .iter()
                        .any(|direct| direct.resource.instance_id == Some(instance))
                {
                    // Preserve an explicit file constraint without advertising a
                    // private or retired location. Never widen it to any file.
                    let Some(key) = reference.resource.content_key.take() else {
                        return false;
                    };
                    reference.resource = ResourceReadConstraint {
                        content_key: Some(key),
                        ..Default::default()
                    };
                }
                seen.insert((
                    reference.source.endpoint_id.clone(),
                    reference.source.remote_id.clone(),
                    reference.resource.clone(),
                ))
            });
        }
        Ok(ZoneQueueSubmission { summaries, entries })
    }
}
