use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use lianyin_share::{
    EndpointId,
    structs::{
        audio_input::{AudioSourceKind, AudioSourceLocation, QueueAudioSource},
        invoke::{AudioSourceSelection, PlayAudioSourceQueueInvoke},
        music::{Music, MusicId, MusicMeta},
        music_list::SourceType,
        request::SharedMusicSummary,
        zone_control::{
            SourceQueueReusePolicy, ZoneAccessError, ZoneQueueSource, ZoneQueueSubmission, ZoneQueueSubmissionEntry,
        },
    },
};

use super::Handler;
use crate::music_player::audio_input::queue::{music_id, network_address};

impl Handler {
    pub(super) async fn collect_audio_selection_content(
        &self,
        params: &PlayAudioSourceQueueInvoke,
    ) -> Result<(String, ZoneQueueSubmission, usize, ZoneQueueSource)> {
        let local: EndpointId = self.local_endpoint_id().parse()?;
        let name = params.queue_name.clone();
        match &params.source {
            AudioSourceSelection::Saved { id, endpoint_id } => {
                let owner = endpoint_id.unwrap_or(local);
                let items = if owner == local {
                    self.list_audio_sources()
                        .await?
                        .into_iter()
                        .filter_map(|source| {
                            let key = match &source.location {
                                AudioSourceLocation::Url { url } => Some(network_address(url).ok()?.to_string()),
                                AudioSourceLocation::File { .. } => None,
                                AudioSourceLocation::LocalCapture { .. } => return None,
                            };
                            Some((source.id, source.name, source.location.kind(), key))
                        })
                        .collect::<Vec<_>>()
                } else {
                    self.endpoint_or_err()?
                        .request_api()
                        .list_audio_sources(&owner.to_string())
                        .await?
                        .into_iter()
                        .map(|source| (source.id, source.name, source.kind, None))
                        .collect()
                };
                let kind = items
                    .iter()
                    .find_map(|(source_id, _, kind, _)| (source_id == id).then_some(*kind))
                    .filter(|kind| matches!(kind, AudioSourceKind::Network | AudioSourceKind::File))
                    .ok_or(ZoneAccessError::InvalidRequest)?;
                let mut rows = QueueRows::default();
                let mut by_address = HashMap::<String, usize>::new();
                let mut selected = None;
                let mut items = items.into_iter().filter(|item| item.2 == kind).collect::<Vec<_>>();
                if let Some((_, title, _, Some(address))) = items.iter().find(|item| item.0 == *id).cloned() {
                    // An alias selected by the user carries its own name and publication.
                    // Keep the first address slot while using that alias's reference.
                    let mut first = true;
                    items.retain_mut(|item| {
                        if item.3.as_ref() != Some(&address) {
                            return true;
                        }
                        let keep = std::mem::take(&mut first);
                        if keep {
                            item.0 = *id;
                            item.1.clone_from(&title);
                        }
                        keep
                    });
                }
                for (source_id, title, _, address) in items {
                    let mut push = || {
                        rows.push(
                            QueueAudioSource::Saved {
                                owner,
                                id: source_id,
                                kind,
                            },
                            &title,
                        )
                    };
                    let index = match address {
                        Some(address) => *by_address.entry(address).or_insert_with(push),
                        None => push(),
                    };
                    if source_id == *id {
                        selected = Some(index);
                    }
                }
                let source = ZoneQueueSource::from_scope(
                    owner,
                    SourceType::Explicit,
                    serde_json::json!({"audio_owner": owner, "kind": kind}),
                    SourceQueueReusePolicy::SameBaselineSequence,
                )?;
                Ok((name, rows.content, selected.context("Audio source not found.")?, source))
            }
            AudioSourceSelection::Location {
                location: AudioSourceLocation::Url { url },
            } => {
                let mut rows = QueueRows::default();
                rows.push_link(network_address(url)?, None);
                let source = ZoneQueueSource::from_scope(
                    params.guard.target.host_endpoint_id,
                    SourceType::Explicit,
                    serde_json::json!({"audio_links": true}),
                    SourceQueueReusePolicy::AppendMissing,
                )?;
                Ok((name, rows.content, 0, source))
            }
            _ => Err(ZoneAccessError::InvalidRequest.into()),
        }
    }
}

pub(super) struct QueueRows {
    pub(super) content: ZoneQueueSubmission,
    summarized: HashSet<MusicId>,
}

impl Default for QueueRows {
    fn default() -> Self {
        Self {
            summarized: HashSet::new(),
            content: ZoneQueueSubmission {
                summaries: Vec::new(),
                entries: Vec::new(),
            },
        }
    }
}

impl QueueRows {
    pub(super) fn push_link(&mut self, url: url::Url, hint: Option<&str>) {
        let title = hint.or_else(|| url.host_str()).unwrap_or_default();
        self.push(QueueAudioSource::Link { url: url.to_string() }, title);
    }

    fn push(&mut self, source: QueueAudioSource, title: &str) -> usize {
        let id = music_id(&source);
        let index = self.content.entries.len();
        // Repetitions have separate occurrences but one description per source.
        if self.summarized.insert(id.clone()) {
            self.content.summaries.push(SharedMusicSummary::from_resolved_music(
                id.clone(),
                None,
                Music {
                    meta: MusicMeta {
                        id: id.clone(),
                        title: title.to_owned(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ));
        }
        self.content.entries.push(ZoneQueueSubmissionEntry {
            local_member_id: None,
            origin: None,
            file: None,
            music_id: id,
            direct_candidates: Vec::new(),
            original_sources: Vec::new(),
            audio_source: Some(source),
        });
        index
    }
}
