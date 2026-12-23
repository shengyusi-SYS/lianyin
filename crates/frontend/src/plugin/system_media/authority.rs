use lianyin_share::structs::{
    emit::{
        ControlAuthorityChangedMsg, ControlAuthorityPublicationDisposition, control_authority_publication_disposition,
    },
    player_state::{PlayerState, ZoneId, ZoneSyncSnapshot},
};

use crate::playback_state::PlaybackFacts;

use crate::plugin::system_media::publish_token::{PublishToken, rotate_guarded_publish_token};
use crate::plugin::system_media::types::SystemMediaCapabilities;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AcceptedAuthorityState {
    pub(crate) publication: Option<ControlAuthorityChangedMsg>,
    pub(crate) active_zone_id: Option<ZoneId>,
    pub(crate) publish_token: PublishToken,
    pub(crate) entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
    pub(crate) capabilities: SystemMediaCapabilities,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AuthorityApplyOutcome {
    pub(crate) disposition: ControlAuthorityPublicationDisposition,
    pub(crate) previous: AcceptedAuthorityState,
    pub(crate) current: AcceptedAuthorityState,
}

#[derive(Clone, Default)]
pub(crate) struct AuthorityIngress {
    facts: PlaybackFacts,
    accepted: AcceptedAuthorityState,
}

impl AuthorityIngress {
    pub(crate) fn apply(&mut self, publication: &ControlAuthorityChangedMsg) -> AuthorityApplyOutcome {
        let previous = self.accepted.clone();
        let disposition = control_authority_publication_disposition(previous.publication.as_ref(), publication);
        if disposition != ControlAuthorityPublicationDisposition::Apply {
            if disposition == ControlAuthorityPublicationDisposition::RejectConflict {
                tracing::warn!(
                    publication_revision = publication.publication_revision,
                    "system media authority publication rejected: conflicting payload for committed revision"
                );
            }
            return AuthorityApplyOutcome {
                disposition,
                previous: previous.clone(),
                current: previous,
            };
        }

        self.facts.apply_control_authority_publication(publication);
        self.accepted.publication = Some(publication.clone());
        self.refresh_identity();
        AuthorityApplyOutcome {
            disposition,
            previous,
            current: self.accepted.clone(),
        }
    }

    fn refresh_identity(&mut self) {
        self.accepted.capabilities = SystemMediaCapabilities::from_facts(&self.facts);
        let revision = self
            .accepted
            .publication
            .as_ref()
            .map_or(0, |p| p.control_authority_revision);
        let target = (revision > 0)
            .then(|| self.facts.effective_current_target().cloned())
            .flatten();
        self.accepted.active_zone_id = target.as_ref().map(|target| target.zone_id.clone());
        self.accepted.entry = self.facts.current_entry_intent();
        self.accepted.publish_token = rotate_guarded_publish_token(
            &self.accepted.publish_token,
            revision,
            target,
            self.facts
                .current_playback_guard()
                .filter(|guard| guard.control_authority_revision > 0),
            self.accepted.entry.clone(),
        );
    }

    pub(crate) fn apply_local_sync(&mut self, snapshot: &ZoneSyncSnapshot) -> Option<AcceptedAuthorityState> {
        if !self.facts.apply_zone_sync_snapshot(snapshot) {
            return None;
        }
        self.refresh_identity();
        Some(self.accepted.clone())
    }

    pub(crate) fn apply_local_player(&mut self, player: &PlayerState) -> Option<AcceptedAuthorityState> {
        if !self.facts.apply_player_state_change(player) {
            return None;
        }
        self.refresh_identity();
        Some(self.accepted.clone())
    }

    pub(crate) fn apply_local_metadata(
        &mut self,
        musics: &[lianyin_share::structs::music::MusicMeta],
    ) -> Option<AcceptedAuthorityState> {
        self.facts.apply_music_metadata_updated(musics);
        let authority = self.facts.control_authority_snapshot.as_ref()?;
        authority.local_zone_id()?;
        Some(self.accepted.clone())
    }

    pub(crate) fn apply_shared_observation(
        &mut self,
        observation: &lianyin_share::structs::emit::ZoneSharedObservationMsg,
    ) -> Option<(
        AcceptedAuthorityState,
        Option<lianyin_share::structs::player_state::PlayerState>,
    )> {
        if !self.facts.apply_shared_observation(observation) {
            return None;
        }
        self.refresh_identity();
        if self.facts.effective_current_target() != Some(&observation.target) {
            return None;
        }
        let player = self.facts.effective_current_state().cloned().map(|mut player| {
            player.control_authority_revision = Some(self.accepted.publish_token.authority_revision);
            if self.accepted.publish_token.guard.is_none() {
                player.playback_state = Some(lianyin_share::structs::player_state::PlaybackState::Paused);
            }
            player
        });
        Some((self.accepted.clone(), player))
    }

    pub(crate) fn accepted_state(&self) -> AcceptedAuthorityState {
        self.accepted.clone()
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::{
        emit::ControlAuthorityChangedMsg,
        player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    };

    use lianyin_share::structs::emit::ControlAuthorityPublicationDisposition;

    use super::AuthorityIngress;

    fn publication(publication_revision: u64, zone_id: &str) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 7,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target(zone_id.to_string()),
                },
                summaries: Vec::new(),
            },
        }
    }

    #[test]
    fn android_authority_ingress_rejects_stale_and_conflicting_publications_without_side_effects() {
        let mut ingress = AuthorityIngress::default();
        let applied = ingress.apply(&publication(5, "zone-new"));
        assert_eq!(applied.disposition, ControlAuthorityPublicationDisposition::Apply);
        assert_eq!(applied.current.publication, Some(publication(5, "zone-new")));
        assert_eq!(applied.current.active_zone_id.as_deref(), Some("zone-new"));
        assert_eq!(applied.current.publish_token.authority_revision, 7);

        let idempotent = ingress.apply(&publication(5, "zone-new"));
        assert_eq!(
            idempotent.disposition,
            ControlAuthorityPublicationDisposition::Idempotent
        );
        assert_eq!(idempotent.previous, idempotent.current);
        let accepted = ingress.accepted_state();

        let stale = ingress.apply(&publication(4, "zone-old"));
        assert_eq!(stale.disposition, ControlAuthorityPublicationDisposition::RejectStale);
        assert_eq!(stale.previous, stale.current);
        assert_eq!(stale.current, accepted);

        let conflict = ingress.apply(&publication(5, "zone-conflict"));
        assert_eq!(
            conflict.disposition,
            ControlAuthorityPublicationDisposition::RejectConflict
        );
        assert_eq!(conflict.previous, conflict.current);
        assert_eq!(conflict.current, accepted);
        assert_eq!(ingress.accepted_state(), accepted);

        let switched = ingress.apply(&publication(6, "zone-next"));
        assert_eq!(switched.disposition, ControlAuthorityPublicationDisposition::Apply);
        assert_eq!(switched.previous, accepted);
        assert_eq!(switched.current.publication, Some(publication(6, "zone-next")));
        assert_eq!(switched.current.active_zone_id.as_deref(), Some("zone-next"));
        assert_eq!(switched.current.publish_token.zone_id.as_deref(), Some("zone-next"));
        assert_eq!(
            switched.current.publish_token.authority_revision,
            switched
                .current
                .publication
                .as_ref()
                .expect("accepted publication")
                .control_authority_revision
        );
    }
}
