//! Qualify ordered delivery against the facts actually installed by the UI.
use super::PlaybackFacts;
use lianyin_share::structs::emit::{PlaybackBaselineProof, PlaybackBaselineRefreshedMsg};
use lianyin_share::structs::player_state::AuthorityLifecyclePhase;

impl PlaybackFacts {
    pub(crate) fn baseline_is_installed(&self, completion: &PlaybackBaselineRefreshedMsg) -> bool {
        let Some(authority) = self.control_authority_snapshot.as_ref() else {
            return false;
        };
        if authority.authority.target() != completion.target.as_ref() {
            return false;
        }
        match completion.proof {
            PlaybackBaselineProof::LocalExact {
                publication_revision,
                control_authority_revision,
                snapshot_version,
            } => {
                let Some(target) = completion.target.as_ref() else {
                    return false;
                };
                self.authority_lifecycle_phase() == AuthorityLifecyclePhase::Active
                    && authority.control_authority_revision == control_authority_revision
                    && authority.local_endpoint_id == Some(target.host_endpoint_id)
                    && self.states_by_zone.get(&target.zone_id).is_some_and(|state| {
                        self.bootstrap_scope_is_current(state)
                            && state
                                .control_authority_publication_revision
                                .is_some_and(|revision| revision >= publication_revision)
                            && state
                                .zone_sync_snapshot_version
                                .is_some_and(|version| version >= snapshot_version)
                    })
            }
            PlaybackBaselineProof::Shared {
                control_authority_revision,
                generation,
                membership_id,
                host_runtime_epoch,
                snapshot_revision,
            } => {
                let Some(target) = completion.target.as_ref() else {
                    return false;
                };
                self.authority_lifecycle_phase() == AuthorityLifecyclePhase::Active
                    && authority.control_authority_revision == control_authority_revision
                    && self.current_shared_observation_generation(target) == Some(generation)
                    && self.current_observed_snapshot(target).is_some_and(|snapshot| {
                        snapshot.host_runtime_epoch == host_runtime_epoch
                            && snapshot.snapshot_revision >= snapshot_revision
                            && snapshot.members.iter().any(|member| {
                                Some(member.endpoint_id) == authority.local_endpoint_id
                                    && member.membership_id == membership_id
                            })
                    })
            }
            PlaybackBaselineProof::AuthorityOnly {
                publication_revision,
                control_authority_revision,
                phase,
            } => {
                phase != AuthorityLifecyclePhase::Active
                    && self.authority_lifecycle_phase() == phase
                    && authority.control_authority_revision == control_authority_revision
                    && self
                        .control_authority_publication
                        .as_ref()
                        .is_some_and(|publication| publication.publication_revision >= publication_revision)
            }
        }
    }
}
