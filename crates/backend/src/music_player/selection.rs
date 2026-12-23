//! A request-scoped effect handed to the existing Zone owner before slow lookup.
//! The factory retains the chosen target for an explicit retry after cancellation;
//! it owns neither the current intent nor an independent playback state machine.

use std::sync::Arc;

use super::input_authority::InputAuthority;
use futures_util::{FutureExt, future::BoxFuture};
use lianyin_share::structs::{
    invoke::PlaylistTrackEntry,
    music::{MusicId, MusicMeta},
    query::PlayCursor,
    zone_control::ZoneEntryStart,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub(crate) struct SelectionGuard {
    pub id: u64,
    pub cancellation: CancellationToken,
    pub activate: bool,
    pub zone_id: String,
    pub authority: InputAuthority,
    commit: Arc<std::sync::Mutex<()>>,
}

impl SelectionGuard {
    pub fn new(id: u64, activate: bool, authority: InputAuthority, zone_id: String) -> Self {
        Self {
            id,
            activate,
            cancellation: authority.preparation_token(),
            authority,
            zone_id,
            commit: Arc::default(),
        }
    }

    pub fn cancel(&self) {
        let _commit = self.commit.lock().unwrap_or_else(|error| error.into_inner());
        self.cancellation.cancel();
    }

    /// Serialize only synchronous publication with revocation, never source I/O.
    pub fn commit<T>(&self, apply: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
        let _commit = self.commit.lock().unwrap_or_else(|error| error.into_inner());
        anyhow::ensure!(
            !self.cancellation.is_cancelled(),
            lianyin_share::structs::invoke::PlaybackActionCancelled
        );
        // Issued by the accepting Zone. Changing the UI's control binding
        // does not revoke this Zone's request; its owner cancels the attempt.
        apply()
    }
}

impl PartialEq for SelectionGuard {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.commit, &other.commit)
    }
}

impl Eq for SelectionGuard {}

pub(crate) type SelectionEffect = Arc<dyn Fn(SelectionGuard) -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct SelectionRequest {
    pub id: u64,
    pub authority: InputAuthority,
    pub activate: bool,
    pub position_ms: u64,
    pub reuse_loaded_track: bool,
    pub key: String,
    pub music_id: Option<MusicId>,
    pub music: Option<MusicMeta>,
    pub queue_id: Option<String>,
    pub cursor: Option<PlayCursor>,
    pub effect: SelectionEffect,
    /// The original request owns this content continuation, including retry.
    pub content: Option<Box<SelectionContent>>,
}

/// Handler-resolved entry and the original preparation effect, before input admission.
#[derive(Clone)]
pub(crate) struct PreparedEntrySelection {
    pub start: Option<ZoneEntryStart>,
    pub queue_id: String,
    pub entry: PlaylistTrackEntry,
    pub effect: SelectionEffect,
}

impl PreparedEntrySelection {
    pub(crate) fn into_request(self, id: u64, authority: InputAuthority) -> SelectionRequest {
        let cursor = PlayCursor::ExplicitEntry {
            entry_id: self.entry.entry_id,
        };
        SelectionRequest {
            id,
            authority,
            activate: self.start.as_ref().is_none_or(|start| !start.paused),
            position_ms: self.start.as_ref().and_then(|start| start.position_ms).unwrap_or(0),
            reuse_loaded_track: self.start.is_none(),
            key: format!("entry:{}:{cursor:?}:{}", self.queue_id, self.entry.music_id),
            music_id: Some(self.entry.music_id),
            music: Some(self.entry.music),
            queue_id: Some(self.queue_id),
            cursor: Some(cursor),
            effect: self.effect,
            content: None,
        }
    }
}

type ContentResult = Result<PreparedEntrySelection, lianyin_share::structs::zone_control::ZoneCommandError>;

/// One result attached to the existing selection, not a pending-request registry.
/// A watch retains the committed entry for the original explicit playback retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectionContentId {
    Local(u64),
    Remote {
        client: lianyin_share::EndpointId,
        receipt: lianyin_share::structs::zone_control::ZoneCommandReceipt,
    },
}

impl SelectionContentId {
    pub(crate) fn input_id(self) -> u64 {
        match self {
            Self::Local(id) => id,
            Self::Remote { receipt, .. } => receipt.input_id,
        }
    }
}

pub(crate) const SOURCE_PREPARATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone)]
pub(crate) struct SelectionContent {
    pub id: SelectionContentId,
    result: tokio::sync::watch::Sender<Option<ContentResult>>,
}

impl SelectionContent {
    pub(crate) fn has_result(&self) -> bool {
        self.result.borrow().is_some()
    }

    pub(crate) fn complete(
        &self,
        result: ContentResult,
    ) -> Result<(), lianyin_share::structs::zone_control::ZoneCommandError> {
        use lianyin_share::structs::zone_control::ZoneAccessError;
        if let Some(previous) = self.result.borrow().as_ref() {
            let same = match (previous, &result) {
                (Ok(left), Ok(right)) => left.queue_id == right.queue_id && left.entry.entry_id == right.entry.entry_id,
                (Err(left), Err(right)) => left == right,
                _ => false,
            };
            return if same {
                Ok(())
            } else {
                Err(ZoneAccessError::Conflict.into())
            };
        }
        self.result.send_replace(Some(result));
        Ok(())
    }

    pub(crate) fn into_request(
        id: SelectionContentId,
        authority: InputAuthority,
        preview: Option<MusicMeta>,
    ) -> SelectionRequest {
        let (result, receiver) = tokio::sync::watch::channel(None::<ContentResult>);
        let deadline = tokio::time::Instant::now() + SOURCE_PREPARATION_TIMEOUT;
        SelectionRequest {
            id: id.input_id(),
            authority,
            activate: true,
            position_ms: 0,
            reuse_loaded_track: false,
            key: format!("content:{id:?}"),
            music_id: None,
            music: preview,
            queue_id: None,
            cursor: None,
            content: Some(Box::new(Self { id, result })),
            effect: Arc::new(move |guard| {
                let mut receiver = receiver.clone();
                async move {
                    // A Play retry can reuse a confirmed entry, never restart an
                    // abandoned upload or extend its original waiting deadline.
                    let known = receiver.borrow().clone();
                    let prepared = match known {
                        Some(result) => result?,
                        None => {
                            anyhow::ensure!(
                                guard.id == id.input_id(),
                                "select the content again to retry submission"
                            );
                            let completed = tokio::time::timeout_at(deadline, receiver.wait_for(Option::is_some))
                                .await
                                .map_err(|_| anyhow::anyhow!("shared content preparation timed out"))?
                                .map_err(|_| anyhow::anyhow!("shared content preparation ended"))?
                                .as_ref()
                                .cloned()
                                .expect("nonempty content result");
                            completed?
                        }
                    };
                    (prepared.effect)(guard).await
                }
                .boxed()
            }),
        }
    }
}

pub(crate) fn next_selection_id() -> u64 {
    lianyin_share::structs::invoke::next_playback_request_id()
}

#[cfg(test)]
pub(crate) mod queue_stage_test_gate {

    type Hold = (tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>);
    static HOLDS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Hold>>> =
        std::sync::LazyLock::new(Default::default);

    pub(crate) fn install(queue_id: &str) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        assert!(
            HOLDS
                .lock()
                .unwrap()
                .insert(queue_id.into(), (entered_tx, release_rx))
                .is_none()
        );
        (entered, release)
    }

    pub(crate) async fn wait(command: &crate::music_player::types::ZoneMessage) {
        let crate::music_player::types::ZoneMessage::LoadMusicListAuthorized { music_list, .. } = command else {
            return;
        };
        let hold = HOLDS.lock().unwrap().remove(&music_list.id);
        if let Some((entered, release)) = hold {
            let _ = entered.send(());
            let _ = release.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::types::{PreciseOperationGrant, PreciseOperationKind};

    #[test]
    fn zone_shared_control_grant_keeps_accepted_lifetime_and_exact_member() {
        use crate::music_player::{input_authority::AcceptedZoneCommand, types::ZoneLifetimeId};
        let lifetime = ZoneLifetimeId::new();
        let client = iroh::SecretKey::from_bytes(&[9; 32]).public();
        let membership = uuid::Uuid::new_v4();
        let accepted = AcceptedZoneCommand::new(42, lifetime, client, membership);
        let authority = InputAuthority::AcceptedZoneCommand {
            revision: 3,
            command: accepted,
        };
        let guard = SelectionGuard::new(42, true, authority.clone(), "shared".into());
        let grant = PreciseOperationGrant::for_selected_track(guard.clone());
        assert!(grant.matches(&"shared".into(), 99, PreciseOperationKind::TrackReplacement));
        assert!(grant.matches_lifetime(lifetime));
        assert!(!grant.matches_lifetime(ZoneLifetimeId::new()));
        assert!(!authority.revoke_member(client, uuid::Uuid::new_v4()));
        assert!(!guard.cancellation.is_cancelled());
        assert!(authority.revoke_member(client, membership));
        assert!(guard.cancellation.is_cancelled());
        assert!(!grant.matches_lifetime(lifetime));
    }

    // T0: an accepted target outlives UI rebinding, but neither another Zone
    // nor a cancelled preparation inherits its operation capability.
    #[test]
    fn playback_selection_grant_keeps_zone_and_revokes_exact_attempt() {
        let zone = "original-zone".to_string();
        let guard = SelectionGuard::new(7, true, InputAuthority::LocalSelection { revision: 2 }, zone.clone());
        let grant = PreciseOperationGrant::issue_for_test(zone.clone(), 2, PreciseOperationKind::Play)
            .for_selection(guard.clone());
        assert!(grant.matches(&zone, 9, PreciseOperationKind::Play));
        assert!(!grant.matches(&"new-zone".into(), 9, PreciseOperationKind::Play));
        assert!(!grant.matches(&zone, 9, PreciseOperationKind::Seek));
        guard.cancel();
        assert!(!grant.matches(&zone, 9, PreciseOperationKind::Play));
        let mut published = false;
        assert!(
            guard
                .commit(|| {
                    published = true;
                    Ok(())
                })
                .is_err()
        );
        assert!(!published);
        let next = SelectionGuard::new(7, true, InputAuthority::LocalSelection { revision: 2 }, zone);
        assert_ne!(guard, next, "same user choice can have a distinct mode preparation");
        next.commit(|| {
            published = true;
            Ok(())
        })
        .unwrap();
        assert!(published);
    }
}
