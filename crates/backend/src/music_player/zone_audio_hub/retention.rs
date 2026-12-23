//! The host owns the decision. Output devices only report consumed media.
//! A seek can carry a decision, never a lease for the previous acquisition.
use std::sync::{Arc, Mutex, OnceLock};

use lianyin_share::structs::{
    request::RenderedMediaSpan,
    resource::{FileContentKey, ResourceObservation},
};
use uuid::Uuid;

use super::{PreciseOperationKind, ZoneAudioHub};
use crate::{
    db::AppDb,
    music_player::{file_range::PlaybackFileDownload, types::LoadSource, zone_audio::timeline::InputTimeline},
    resource_publication::RetentionPolicy,
};

type InputMap = Arc<Mutex<InputTimeline>>;

#[derive(PartialEq, Eq)]
enum SelectionIdentity {
    Origin(blake3::Hash),
    // No validator. Only the exact acquisition can carry the play decision.
    Acquisition(Uuid),
    Local(ResourceObservation),
}

pub(super) struct Decision {
    identity: SelectionIdentity,
    policy: Arc<OnceLock<Option<RetentionPolicy>>>,
}

enum Selected {
    Original(Arc<PlaybackFileDownload>),
    Cache(ResourceObservation, FileContentKey, Option<String>),
}

impl Selected {
    fn from_source(source: &LoadSource) -> Option<Self> {
        match source {
            LoadSource::RemoteStream {
                acquisition: Some(file),
                ..
            }
            | LoadSource::External {
                acquisition: Some(file),
                ..
            }
            | LoadSource::LocalFile {
                acquisition: Some(file),
                ..
            } if file.retaining() => Some(Self::Original(file.clone())),
            LoadSource::LocalFile {
                resource: Some(local), ..
            } if local.origin.retention == Some(lianyin_share::structs::resource::ResourceRetention::Cache) => {
                Some(Self::Cache(
                    local.playback_observation()?,
                    local.content_key.clone()?,
                    local.origin.root.clone(),
                ))
            }
            _ => None,
        }
    }

    fn identity(&self) -> SelectionIdentity {
        match self {
            Self::Original(file) => match file.version {
                Some(version) => SelectionIdentity::Origin(version),
                None => SelectionIdentity::Acquisition(file.acquisition_id()),
            },
            Self::Cache(observation, ..) => SelectionIdentity::Local(*observation),
        }
    }
}

enum Boundary {
    File,
    Mixed(Uuid, InputMap),
}

/// Cloned retirement fragments share the first presentation and its ownership.
pub(super) struct Presentation {
    host: AppDb,
    selected: Selected,
    origin_us: i64,
    boundary: Boundary,
    decision: Arc<OnceLock<Option<RetentionPolicy>>>,
    grant: OnceLock<Arc<()>>,
}

impl Presentation {
    fn bind(
        host: AppDb,
        selected: Selected,
        boundary: Boundary,
        origin_us: i64,
        operation: PreciseOperationKind,
        previous: Option<Decision>,
    ) -> (Arc<Self>, Decision) {
        let identity = selected.identity();
        let decision = previous
            .filter(|old| {
                !matches!(
                    operation,
                    PreciseOperationKind::Play | PreciseOperationKind::TrackReplacement
                ) && old.identity == identity
            })
            .map(|old| old.policy)
            .unwrap_or_default();
        let last = Decision {
            identity,
            policy: decision.clone(),
        };
        let playback = Arc::new(Presentation {
            host,
            selected,
            boundary,
            origin_us,
            decision,
            grant: OnceLock::new(),
        });
        if playback.decision.get().is_some() {
            playback.activate();
        }
        (playback, last)
    }

    pub(super) fn observe(&self, spans: &[RenderedMediaSpan]) {
        if self.grant.get().is_some() || spans.is_empty() {
            return;
        }
        let audible =
            spans.iter().any(|span| {
                if span.start_us >= span.end_us || span.end_us <= self.origin_us {
                    return false;
                }
                match &self.boundary {
                    Boundary::File => true,
                    Boundary::Mixed(id, timeline) => timeline
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .presented_input(*id, self.origin_us, span.start_us.max(self.origin_us), span.end_us),
                }
            });
        if audible {
            self.activate();
        }
    }

    fn activate(&self) {
        self.grant.get_or_init(|| {
            let db = &self.host;
            let policy = self.decision.get_or_init(|| {
                let root = match &self.selected {
                    Selected::Original(file) => file.root(),
                    Selected::Cache(_, _, root) => root.as_deref(),
                };
                db.complete_copy_sender().policy_for(root)
            });
            let grant = Arc::new(());
            match (&self.selected, policy) {
                (Selected::Original(file), Some(policy)) => file.presented(&grant, policy),
                (Selected::Original(file), None) => file.stop_retaining(),
                (Selected::Cache(observation, key, _), Some(policy)) if policy.target.is_some() => {
                    db.complete_copy_sender().replay(db, *observation, key, policy);
                }
                (Selected::Cache(..), _) => {}
            }
            grant
        });
    }
}

impl ZoneAudioHub {
    pub(crate) fn bind_playback_file(
        &mut self,
        source: Option<&LoadSource>,
        operation: PreciseOperationKind,
        raw: bool,
        queue: Option<Uuid>,
        timeline: Option<InputMap>,
    ) {
        self.presentation = None;
        let previous = self.last_decision.take();
        let Some(execution) = &self.committed_execution else {
            return;
        };
        let Some(selected) = source.and_then(Selected::from_source) else {
            return;
        };
        let boundary = if raw {
            Boundary::File
        } else if let (Some(id), Some(timeline)) = (queue, timeline) {
            Boundary::Mixed(id, timeline)
        } else {
            return;
        };
        let (playback, decision) = Presentation::bind(
            AppDb::get(),
            selected,
            boundary,
            execution.mapping.timeline_origin_zone_us,
            operation,
            previous,
        );
        self.last_decision = Some(decision);
        self.presentation = Some(playback);
    }

    pub(crate) fn observe_playback(&self, spans: &[RenderedMediaSpan]) {
        if let Some(transaction) = &self.teardown_transaction {
            transaction.observe_playback(spans);
        } else if let Some(presentation) = &self.presentation {
            presentation.observe(spans);
        }
    }
}

impl super::PreciseTeardownTransaction {
    pub(crate) fn observe_playback(&self, spans: &[RenderedMediaSpan]) {
        if let Some(presentation) = &self.presentation {
            presentation.observe(spans);
        }
    }
}

#[cfg(test)]
mod tests;
