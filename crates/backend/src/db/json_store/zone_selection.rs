//! Selection commits and legacy upgrade in the original authority bundle.

use super::*;
use lianyin_share::EndpointId;
use lianyin_share::structs::zone_control::ZoneTarget;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum LegacyLocalSelection {
    Active { zone_id: ZoneId },
    Frozen { last_zone_id: Option<ZoneId> },
}

impl JsonStore {
    /// Serialize the selection check and synchronous input admission with selection commits.
    /// The closure must not await or re-enter the DB; lock order is DB then input registry.
    pub(crate) fn with_current_playback_selection<T>(
        &self,
        expected: &lianyin_share::structs::invoke::PlaybackAuthorityGuard,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        use lianyin_share::structs::{player_state::AuthorityLifecyclePhase, zone_control::ZoneAccessError};
        let _lock = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let bundle = self
            .load::<CommittedAuthorityBundle>("authority_bundle.json")?
            .ok_or(ZoneAccessError::StaleRevision)?;
        let phase = match &bundle.snapshot.authority {
            ZoneControlAuthorityState::Active { .. } => AuthorityLifecyclePhase::Active,
            ZoneControlAuthorityState::Frozen { last_target: Some(_) } => AuthorityLifecyclePhase::Frozen,
            _ => AuthorityLifecyclePhase::MissingAfterEstablished,
        };
        anyhow::ensure!(
            bundle.snapshot.control_authority_revision == expected.control_authority_revision
                && bundle.snapshot.authority.target() == Some(&expected.target)
                && phase == expected.authority_phase,
            ZoneAccessError::StaleRevision
        );
        if let Some(remote) = expected.remote {
            self.validate_playback_membership(&expected.target, remote.membership_id)?;
        }
        admit()
    }

    /// Explicit inputs retain membership authority, independently of UI selection.
    pub(crate) fn with_zone_playback_membership<T>(
        &self,
        target: &ZoneTarget,
        membership_id: uuid::Uuid,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let _lock = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        self.validate_playback_membership(target, membership_id)?;
        admit()
    }

    // Caller holds write_lock; do not re-enter it while admitting input.
    pub(super) fn validate_playback_membership(&self, target: &ZoneTarget, membership_id: uuid::Uuid) -> Result<()> {
        use lianyin_share::structs::zone_control::{JoinedZoneStatus, ZoneAccessError};
        let epoch = self.zone_peer_relationship_epoch(target.host_endpoint_id)?;
        let player: PlayerConfig = self.load("player.json")?.unwrap_or_default();
        anyhow::ensure!(
            player.joined_zones.iter().any(|joined| joined.target == *target
                && joined.membership_id == membership_id
                && joined.relationship_epoch == epoch
                && joined.status == JoinedZoneStatus::Joined),
            ZoneAccessError::NotMember
        );
        Ok(())
    }

    pub(crate) fn clear_frozen_zone_selection(
        &self,
        expected: &ZoneControlAuthoritySnapshot,
    ) -> Result<Option<AuthorityCommitResult>> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let Some(previous) = self.load::<CommittedAuthorityBundle>("authority_bundle.json")? else {
            return Ok(None);
        };
        if !matches!(expected.authority, ZoneControlAuthorityState::Frozen { .. })
            || previous.snapshot.authority != expected.authority
            || previous.snapshot.control_authority_revision != expected.control_authority_revision
        {
            return Ok(None);
        }
        // Only the captured selection is revoked. Retain newer owner summaries
        // and their publication/version identities under the same write lock.
        let mut snapshot = previous.snapshot.clone();
        snapshot.authority = ZoneControlAuthorityState::Frozen { last_target: None };
        let (bundle, result) =
            crate::music_player::control_authority::prepare_authority_commit(Some(&previous), snapshot)?;
        if result.changed {
            self.save_inner("authority_bundle.json", &bundle)?;
        }
        Ok(Some(result))
    }

    pub(crate) fn select_zone_target(
        &self,
        local_endpoint_id: EndpointId,
        target: ZoneTarget,
    ) -> Result<AuthorityCommitResult> {
        use lianyin_share::structs::zone_control::{JoinedZoneStatus, ZoneAccessError};
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        if target.host_endpoint_id == local_endpoint_id {
            let zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
            anyhow::ensure!(
                zones.iter().any(|zone| zone.id == target.zone_id),
                ZoneAccessError::ZoneGone
            );
        } else {
            let epoch = self.zone_peer_relationship_epoch(target.host_endpoint_id)?;
            let player: PlayerConfig = self.load("player.json")?.unwrap_or_default();
            anyhow::ensure!(
                player.joined_zones.iter().any(|joined| joined.target == target
                    && joined.relationship_epoch == epoch
                    && joined.status == JoinedZoneStatus::Joined),
                ZoneAccessError::NotMember
            );
        }
        let previous = self.get_committed_authority_bundle()?;
        self.commit_selected_target(previous.as_ref(), local_endpoint_id, target)
    }

    /// The caller checks admission and retains the JSON write lock through publication.
    pub(super) fn commit_selected_target(
        &self,
        previous: Option<&CommittedAuthorityBundle>,
        local_endpoint_id: EndpointId,
        target: ZoneTarget,
    ) -> Result<AuthorityCommitResult> {
        let mut snapshot = previous.map(|bundle| bundle.snapshot.clone()).unwrap_or_default();
        snapshot.local_endpoint_id = Some(local_endpoint_id);
        snapshot.authority = ZoneControlAuthorityState::Active { target };
        let (bundle, result) = crate::music_player::control_authority::prepare_authority_commit(previous, snapshot)?;
        if result.changed {
            self.save_inner("authority_bundle.json", &bundle)?;
        }
        Ok(result)
    }

    pub(crate) fn migrate_zone_selection_target(&self, local_endpoint_id: EndpointId) -> Result<bool> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let Some(mut value) = self.load::<Value>("authority_bundle.json")? else {
            return Ok(false);
        };
        if serde_json::from_value::<CommittedAuthorityBundle>(value.clone()).is_ok() {
            return Ok(false);
        }
        let authority = value
            .get_mut("snapshot")
            .and_then(|snapshot| snapshot.get_mut("authority"))
            .context("committed Zone selection is missing")?;
        let local = |zone_id| ZoneTarget {
            zone_id,
            host_endpoint_id: local_endpoint_id,
        };
        let upgraded = match serde_json::from_value::<LegacyLocalSelection>(authority.clone())
            .context("committed Zone selection is neither the supported legacy nor current format")?
        {
            LegacyLocalSelection::Active { zone_id } => ZoneControlAuthorityState::Active { target: local(zone_id) },
            LegacyLocalSelection::Frozen { last_zone_id } => ZoneControlAuthorityState::Frozen {
                last_target: last_zone_id.map(local),
            },
        };
        *authority = serde_json::to_value(upgraded)?;
        value["snapshot"]["local_endpoint_id"] = serde_json::to_value(local_endpoint_id)?;
        // Validate the whole existing bundle before replacing it. Preserve the
        // original revisions and ancillary fields; damage never resets state.
        let _: CommittedAuthorityBundle = serde_json::from_value(value.clone())?;
        self.save_inner("authority_bundle.json", &value)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // T1: exercise the existing JSON persistence boundary with synthetic state.
    // This upgrade must preserve the original publication and owner versions.
    #[test]
    fn zone_shared_control_selection_upgrade_preserves_committed_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonStore::new(dir.path().to_owned()).unwrap();
        let host = SecretKey::generate().public();
        for (old, new) in [
            (
                json!({"Active": {"zone_id": "default"}}),
                json!({"Active": {"target": {"zone_id": "default", "host_endpoint_id": host}}}),
            ),
            (
                json!({"Frozen": {"last_zone_id": "default"}}),
                json!({"Frozen": {"last_target": {"zone_id": "default", "host_endpoint_id": host}}}),
            ),
            (
                json!({"Frozen": {"last_zone_id": null}}),
                json!({"Frozen": {"last_target": null}}),
            ),
        ] {
            let original = json!({
                "publication_revision": 23,
                "snapshot": {"control_authority_revision": 7, "authority": old, "summaries": []},
                "committed_zone_versions": {"default": 19}
            });
            store.save("authority_bundle.json", &original).unwrap();
            assert!(store.migrate_zone_selection_target(host).unwrap());
            let mut expected = original;
            expected["snapshot"]["authority"] = new;
            expected["snapshot"]["local_endpoint_id"] = serde_json::to_value(host).unwrap();
            let upgraded = store.load::<Value>("authority_bundle.json").unwrap().unwrap();
            assert_eq!(upgraded, expected);
            assert!(!store.migrate_zone_selection_target(host).unwrap());
        }
    }

    #[test]
    fn zone_shared_control_selection_upgrade_rejects_damage_without_rewriting() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonStore::new(dir.path().to_owned()).unwrap();
        let original = json!({
            "publication_revision": 23,
            "snapshot": {"control_authority_revision": 7, "authority": {"Active": {}}, "summaries": []},
            "committed_zone_versions": {"default": 19}
        });
        store.save("authority_bundle.json", &original).unwrap();
        assert!(
            store
                .migrate_zone_selection_target(SecretKey::generate().public())
                .is_err()
        );
        assert_eq!(store.load::<Value>("authority_bundle.json").unwrap().unwrap(), original);
    }
    #[test]
    fn zone_shared_control_selection_admission_checks_full_identity_without_writing() {
        use lianyin_share::structs::invoke::PlaybackAuthorityGuard;
        use lianyin_share::structs::player_state::AuthorityLifecyclePhase;
        let dir = tempfile::tempdir().unwrap();
        let store = JsonStore::new(dir.path().to_owned()).unwrap();
        let target = ZoneTarget {
            zone_id: "same-name".into(),
            host_endpoint_id: SecretKey::generate().public(),
        };
        let bundle = CommittedAuthorityBundle {
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(target.host_endpoint_id),
                control_authority_revision: 7,
                authority: ZoneControlAuthorityState::Active { target: target.clone() },
                summaries: vec![],
            },
            ..Default::default()
        };
        store.save("authority_bundle.json", &bundle).unwrap();
        let guard = PlaybackAuthorityGuard {
            target,
            remote: None,
            control_authority_revision: 7,
            authority_phase: AuthorityLifecyclePhase::Active,
        };
        let admitted = std::cell::Cell::new(0);
        store
            .with_current_playback_selection(&guard, || {
                admitted.set(1);
                Ok(())
            })
            .unwrap();
        for mut stale in [guard.clone(), guard.clone(), guard.clone()] {
            match admitted.get() {
                1 => stale.target.host_endpoint_id = SecretKey::generate().public(),
                2 => stale.control_authority_revision += 1,
                _ => stale.authority_phase = AuthorityLifecyclePhase::Frozen,
            }
            assert!(
                store
                    .with_current_playback_selection::<()>(&stale, || {
                        panic!("stale selection must not admit an urgent command")
                    })
                    .is_err()
            );
            admitted.set(admitted.get() + 1);
        }
        assert_eq!(
            store
                .load::<CommittedAuthorityBundle>("authority_bundle.json")
                .unwrap()
                .unwrap(),
            bundle
        );
    }
}
