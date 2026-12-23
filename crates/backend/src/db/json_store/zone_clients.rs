//! Atomic persistence for client membership. Output commit uses the existing
//! relation CAS in the parent module, under exactly the same file lock.

use super::*;
use crate::db::zone_clients::JoinedZoneDetailsRead;
use crate::music_player::client_members::{self, BeginZoneJoin};
use lianyin_share::structs::zone_control::{JoinedZoneStatus, ZoneTarget};
use lianyin_share::{
    EndpointId,
    structs::zone_control::{
        JoinedZoneTarget, ZoneAccessError, ZoneCapabilities, ZoneJoinRequest, ZoneJoinStatus, ZoneProviderConsent,
    },
};
use uuid::Uuid;

impl JsonStore {
    pub(crate) fn zone_control_member(
        &self,
        zone_id: &ZoneId,
        client: EndpointId,
    ) -> Result<lianyin_share::structs::zone_control::ZoneClientMembership> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let zone = zones
            .iter()
            .find(|zone| &zone.id == zone_id)
            .ok_or(ZoneAccessError::ZoneGone)?;
        self.zone_member_in_config(zone, client)
    }

    // Caller holds the original JSON lock, including through a Queue commit.
    pub(super) fn zone_member_in_config(
        &self,
        zone: &ZoneConfig,
        client: EndpointId,
    ) -> Result<lianyin_share::structs::zone_control::ZoneClientMembership> {
        let epoch = self.zone_peer_relationship_epoch(client)?;
        zone.collaboration
            .members
            .iter()
            .find(|member| member.endpoint_id == client && member.relationship_epoch == epoch)
            .cloned()
            .ok_or_else(|| ZoneAccessError::NotMember.into())
    }
    // Called under the same JSON lock for a write; read-only admission can use
    // the identical current relationship projection without inventing an ACL.
    pub(crate) fn zone_peer_relationship_epoch(&self, client: EndpointId) -> Result<u64> {
        use lianyin_share::structs::identity::PeerRelationViewKind;
        let peers: Vec<PeerProfile> = self.load("peers.json")?.unwrap_or_default();
        let policy: NetworkPolicy = self.load("network_policy.json")?.unwrap_or_default();
        let peer = peers
            .iter()
            .find(|peer| peer.public_key == client)
            .ok_or(ZoneAccessError::CapabilityDenied)?;
        let facts = peer.relationship_facts(&policy);
        anyhow::ensure!(
            facts.kinds.iter().any(|kind| matches!(
                kind,
                PeerRelationViewKind::BoundDevice
                    | PeerRelationViewKind::OutboundAuthorized
                    | PeerRelationViewKind::InboundAccessible
            )),
            ZoneAccessError::CapabilityDenied
        );
        Ok(peer.relationship_epoch)
    }

    pub(super) fn validate_zone_join_relationship(&self, zone: &ZoneConfig, request_id: Uuid) -> Result<()> {
        let join = zone
            .collaboration
            .joins
            .iter()
            .find(|join| join.request.request_id == request_id)
            .ok_or(ZoneAccessError::OperationUnknown)?;
        anyhow::ensure!(
            self.zone_peer_relationship_epoch(join.request.client_endpoint_id)? == join.relationship_epoch,
            ZoneAccessError::StaleRevision
        );
        Ok(())
    }

    fn update_zone_clients<T>(&self, zone_id: &ZoneId, edit: impl FnOnce(&mut ZoneConfig) -> Result<T>) -> Result<T> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let zone = zones
            .iter_mut()
            .find(|zone| &zone.id == zone_id)
            .ok_or(ZoneAccessError::ZoneGone)?;
        let result = edit(zone)?;
        client_members::trim_join_results(zone);
        retain_zone_output_metadata(zone);
        self.save_inner("zones.json", &zones)?;
        Ok(result)
    }

    pub(crate) fn begin_zone_join(&self, mut input: BeginZoneJoin) -> Result<ZoneJoinRequest> {
        let zone_id = input.target.zone_id.clone();
        self.update_zone_clients(&zone_id, |zone| {
            let epoch = self.zone_peer_relationship_epoch(input.client)?;
            if input.output.is_none() && input.client_consented && !input.host_consented {
                let policy = self
                    .load::<PlayerConfig>("player.json")?
                    .unwrap_or_default()
                    .zone_peer_policy(input.client, epoch);
                if policy.auto_approve {
                    input.host_consented = true;
                    input.initial_capabilities = policy.initial_capabilities;
                }
            }
            let request = client_members::begin_join(zone, input, epoch)?;
            if request.status == ZoneJoinStatus::Preparing && request.output.is_none() {
                return Ok(client_members::commit_join(zone, request.request_id, None)?);
            }
            Ok(request)
        })
    }

    pub(crate) fn decide_zone_join(
        &self,
        zone_id: &ZoneId,
        request_id: Uuid,
        caller: EndpointId,
        initial_capabilities: lianyin_share::structs::zone_control::ZoneCapabilities,
        accept: bool,
    ) -> Result<ZoneJoinRequest> {
        self.update_zone_clients(zone_id, |zone| {
            self.validate_zone_join_relationship(zone, request_id)?;
            let request = client_members::decide_join(zone, request_id, caller, initial_capabilities, accept)?;
            if request.status == ZoneJoinStatus::Preparing && request.output.is_none() {
                return Ok(client_members::commit_join(zone, request_id, None)?);
            }
            Ok(request)
        })
    }

    pub(crate) fn cancel_zone_join(
        &self,
        zone_id: &ZoneId,
        request_id: Uuid,
        caller: EndpointId,
    ) -> Result<ZoneJoinRequest> {
        self.update_zone_clients(zone_id, |zone| {
            Ok(client_members::cancel_join(zone, request_id, caller)?)
        })
    }

    pub(crate) fn set_zone_client_capabilities(
        &self,
        zone_id: &ZoneId,
        client: EndpointId,
        membership_id: Uuid,
        capabilities: ZoneCapabilities,
    ) -> Result<()> {
        self.update_zone_clients(zone_id, |zone| {
            let epoch = self.zone_peer_relationship_epoch(client)?;
            anyhow::ensure!(
                zone.collaboration
                    .members
                    .iter()
                    .any(|member| member.endpoint_id == client && member.relationship_epoch == epoch),
                ZoneAccessError::NotMember
            );
            Ok(client_members::set_capabilities(
                zone,
                client,
                membership_id,
                capabilities,
            )?)
        })
    }

    /// Called in a DeviceManager turn, immediately before retiring precisely the
    /// returned output runtimes. No caller may re-resolve them after an await.
    pub(crate) fn remove_zone_client(
        &self,
        zone_id: &ZoneId,
        client: EndpointId,
        membership_id: Uuid,
    ) -> Result<Vec<RemoteZoneDeviceRelation>> {
        self.update_zone_clients(zone_id, |zone| {
            Ok(client_members::remove_member(zone, client, membership_id)?)
        })
    }

    pub(crate) fn recover_zone_joins(&self) -> Result<()> {
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            for zone in zones {
                client_members::abort_uncommitted_after_restart(zone);
            }
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn record_zone_join_output_result(
        &self,
        zone_id: &ZoneId,
        request_id: Uuid,
        result: lianyin_share::structs::zone_control::ZoneJoinOutputResult,
    ) -> Result<ZoneJoinRequest> {
        self.update_zone_clients(zone_id, |zone| {
            let request = &mut zone
                .collaboration
                .joins
                .iter_mut()
                .find(|join| join.request.request_id == request_id)
                .ok_or(ZoneAccessError::OperationUnknown)?
                .request;
            anyhow::ensure!(
                request.status == ZoneJoinStatus::Committed && request.output.is_some(),
                ZoneAccessError::Conflict
            );
            request.output_result.get_or_insert(result);
            Ok(request.clone())
        })
    }

    pub(crate) fn abort_zone_joins_before_relationship(&self, client: EndpointId, before_epoch: u64) -> Result<()> {
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            for zone in zones {
                for join in &mut zone.collaboration.joins {
                    if join.request.client_endpoint_id == client
                        && join.relationship_epoch < before_epoch
                        && !join.request.status.is_terminal()
                    {
                        join.request.status = ZoneJoinStatus::Aborted {
                            reason: lianyin_share::structs::zone_control::ZoneJoinAbortReason::RelationChanged,
                        };
                    }
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    // Caller holds write_lock, so registration and invalidation cannot race a
    // player.json commit. Cancellation also fences absent -> joined -> absent.
    fn invalidate_joined_zone_reads(&self, target: &ZoneTarget) {
        self.joined_zone_reads.invalidate(|key| key == target);
    }

    pub(crate) fn begin_joined_zone_details_read(&self, target: ZoneTarget) -> Result<JoinedZoneDetailsRead> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let relationship_epoch = self.zone_peer_relationship_epoch(target.host_endpoint_id)?;
        let player: PlayerConfig = self.load("player.json")?.unwrap_or_default();
        let expected = player.joined_zones.into_iter().find(|entry| entry.target == target);
        anyhow::ensure!(
            !expected
                .as_ref()
                .is_some_and(|entry| entry.relationship_epoch == relationship_epoch
                    && matches!(entry.status, JoinedZoneStatus::PendingLeave { .. })),
            ZoneAccessError::NotMember
        );
        let lease = self.joined_zone_reads.begin(target.clone());
        Ok(JoinedZoneDetailsRead {
            target,
            relationship_epoch,
            expected,
            lease,
        })
    }

    pub(crate) fn apply_joined_zone_details(
        &self,
        read: &JoinedZoneDetailsRead,
        member: Option<(Uuid, String)>,
    ) -> Result<()> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut player: PlayerConfig = self.load("player.json")?.unwrap_or_default();
        anyhow::ensure!(
            !read.lease.is_cancelled()
                && self.zone_peer_relationship_epoch(read.target.host_endpoint_id)? == read.relationship_epoch
                && player.joined_zones.iter().find(|entry| entry.target == read.target) == read.expected.as_ref(),
            ZoneAccessError::StaleRevision
        );
        let next = member.map(|(membership_id, name)| JoinedZoneTarget {
            target: read.target.clone(),
            relationship_epoch: read.relationship_epoch,
            name,
            membership_id,
            status: JoinedZoneStatus::Joined,
        });
        if next != read.expected {
            self.invalidate_joined_zone_reads(&read.target);
            player.joined_zones.retain(|entry| entry.target != read.target);
            player.joined_zones.extend(next);
            self.save_inner("player.json", &player)?;
        }
        Ok(())
    }

    /// Adopt display facts from a validated observation without changing membership.
    pub(crate) fn refresh_joined_zone_name(&self, target: &ZoneTarget, membership_id: Uuid, name: &str) -> Result<()> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut player: PlayerConfig = self.load("player.json")?.unwrap_or_default();
        let epoch = self.zone_peer_relationship_epoch(target.host_endpoint_id)?;
        let entry = player
            .joined_zones
            .iter_mut()
            .find(|entry| {
                entry.target == *target
                    && entry.membership_id == membership_id
                    && entry.relationship_epoch == epoch
                    && entry.status == JoinedZoneStatus::Joined
            })
            .ok_or(ZoneAccessError::NotMember)?;
        if entry.name != name {
            entry.name = name.to_owned();
            self.invalidate_joined_zone_reads(target);
            self.save_inner("player.json", &player)?;
        }
        Ok(())
    }

    pub(crate) fn mark_joined_zone_leaving(
        &self,
        target: &ZoneTarget,
        membership_id: Uuid,
    ) -> Result<Option<AuthorityCommitResult>> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut player: PlayerConfig = self.load("player.json")?.unwrap_or_default();
        let index = player
            .joined_zones
            .iter()
            .position(|entry| &entry.target == target)
            .ok_or(ZoneAccessError::NotMember)?;
        let entry = &mut player.joined_zones[index];
        anyhow::ensure!(
            entry.membership_id == membership_id
                && self.zone_peer_relationship_epoch(target.host_endpoint_id)? == entry.relationship_epoch,
            ZoneAccessError::StaleRevision
        );
        let selection = self
            .get_committed_authority_bundle()?
            .filter(|bundle| bundle.snapshot.authority.target() == Some(target));
        let previous_status = std::mem::replace(&mut entry.status, JoinedZoneStatus::PendingLeave { membership_id });
        self.save_inner("player.json", &player)?;

        // Serialize with explicit selection changes. If the second save fails,
        // restore the visible membership while we still own the writer lock.
        let commit = selection
            .as_ref()
            .map(|previous| {
                let local = previous
                    .snapshot
                    .local_endpoint_id
                    .context("missing local Zone identity")?;
                let default = ZoneTarget {
                    host_endpoint_id: local,
                    zone_id: lianyin_share::structs::player_state::DEFAULT_ZONE_ID.into(),
                };
                self.commit_selected_target(Some(previous), local, default)
            })
            .transpose();
        if commit.is_err() {
            player.joined_zones[index].status = previous_status;
            self.save_inner("player.json", &player)?;
        } else {
            self.invalidate_joined_zone_reads(target);
        }
        commit
    }

    pub(crate) fn finish_joined_zone_leave(
        &self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
        membership_id: Uuid,
    ) -> Result<()> {
        self.update("player.json", |player: &mut PlayerConfig| {
            if player
                .joined_zones
                .iter()
                .any(|entry| &entry.target == target && entry.membership_id == membership_id)
            {
                self.invalidate_joined_zone_reads(target);
            }
            player
                .joined_zones
                .retain(|entry| &entry.target != target || entry.membership_id != membership_id);
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn set_zone_peer_policy(
        &self,
        peer: EndpointId,
        policy: lianyin_share::structs::zone_control::ZonePeerPolicy,
    ) -> Result<()> {
        self.update("player.json", |player: &mut PlayerConfig| {
            let epoch = self.zone_peer_relationship_epoch(peer)?;
            if policy == Default::default() {
                player.zone_peer_policies.remove(&peer);
            } else {
                player.zone_peer_policies.insert(peer, (epoch, policy));
            }
            Ok(())
        })
        .map(|_| ())
    }

    pub(crate) fn save_zone_provider_consent(&self, mut consent: ZoneProviderConsent) -> Result<ZoneJoinRequest> {
        let id = consent.request.request_id;
        let player = self.update("player.json", |player: &mut PlayerConfig| {
            anyhow::ensure!(
                self.zone_peer_relationship_epoch(consent.request.target.host_endpoint_id)?
                    == consent.relationship_epoch,
                ZoneAccessError::StaleRevision
            );
            let index = player
                .provider_zone_consents
                .iter()
                .position(|entry| entry.request.request_id == id);
            if let Some(index) = index {
                let existing = &mut player.provider_zone_consents[index];
                if existing.request.target != consent.request.target
                    || existing.relationship_epoch != consent.relationship_epoch
                    || existing.request.output != consent.request.output
                    || existing.request.client_endpoint_id != consent.request.client_endpoint_id
                {
                    return Err(ZoneAccessError::Conflict.into());
                }
                if existing.request.status.is_terminal() {
                    if existing.request.status == ZoneJoinStatus::Committed
                        && consent.request.status == ZoneJoinStatus::Committed
                        && existing.request.output_result.is_none()
                    {
                        existing.request.output_result = consent.request.output_result;
                    }
                    return Ok(());
                }
                if consent.request.invitation && existing.accepted.is_some() && consent.request.is_pending() {
                    anyhow::ensure!(
                        consent.accepted.is_none() || consent.accepted == existing.accepted,
                        ZoneAccessError::Conflict
                    );
                }
                consent.accepted = consent.accepted.or(existing.accepted);
            }
            if consent.request.invitation
                && consent.request.status == ZoneJoinStatus::AwaitingConsent
                && let Some(accept) = consent.accepted
            {
                // The host still owns the final outcome. Preserve our choice
                // even if its response was lost or an older snapshot arrives.
                consent.request.client_consented = accept;
                consent.request.status = ZoneJoinStatus::Preparing;
            }
            if let Some(index) = index {
                player.provider_zone_consents[index] = consent;
            } else {
                player.provider_zone_consents.push(consent);
            }
            let mut excess = player
                .provider_zone_consents
                .iter()
                .filter(|c| !c.request.is_pending())
                .count()
                .saturating_sub(client_members::RETAINED_JOIN_RESULTS);
            player.provider_zone_consents.retain(|c| {
                if excess > 0 && !c.request.is_pending() {
                    excess -= 1;
                    false
                } else {
                    true
                }
            });
            Ok(())
        })?;
        player
            .provider_zone_consents
            .into_iter()
            .find(|item| item.request.request_id == id)
            .map(|item| item.request)
            .ok_or_else(|| ZoneAccessError::OperationUnknown.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::zone_control::{ZoneJoinOutput, ZoneTarget};

    fn config() -> ZoneConfig {
        serde_json::from_value(serde_json::json!({
            "id": "zone-a", "name": "Zone A", "device_ids": [], "volume": 1.0,
            "playback_position": null, "playback_state": "Stopped", "sort_order": 1,
        }))
        .unwrap()
    }

    fn input(host_consented: bool, client_consented: bool, output: bool) -> BeginZoneJoin {
        BeginZoneJoin {
            initial_capabilities: Default::default(),
            automatic_resume: false,
            target: ZoneTarget {
                zone_id: "zone-a".into(),
                host_endpoint_id: SecretKey::from([1; 32]).public(),
            },
            client: SecretKey::from([2; 32]).public(),
            output: output.then(|| ZoneJoinOutput {
                device_id: "speaker".into(),
                share_revision: 3,
            }),
            host_consented,
            client_consented,
        }
    }

    #[test]
    fn zone_shared_membership_consent_and_independent_actions() -> Result<()> {
        for (host, client, expected) in [
            (false, false, ZoneJoinStatus::AwaitingConsent),
            (true, false, ZoneJoinStatus::AwaitingConsent),
            (false, true, ZoneJoinStatus::AwaitingConsent),
            (true, true, ZoneJoinStatus::Preparing),
        ] {
            let mut zone = config();
            let request = client_members::begin_join(&mut zone, input(host, client, true), 0)?;
            assert_eq!(request.status, expected);
            assert_eq!(
                client_members::begin_join(&mut zone, input(host, client, true), 0)?,
                request
            );
            assert!(zone.collaboration.members.is_empty());
        }
        for invite_first in [true, false] {
            let mut zone = config();
            let mut invite = input(true, false, false);
            invite.initial_capabilities = ZoneCapabilities::ALL;
            let application = input(false, true, false);
            let (first, second) = if invite_first {
                (invite, application)
            } else {
                (application, invite)
            };
            let original = client_members::begin_join(&mut zone, first, 0)?;
            let combined = client_members::begin_join(&mut zone, second, 0)?;
            assert_eq!(original.request_id, combined.request_id);
            client_members::commit_join(&mut zone, combined.request_id, None)?;
            assert_eq!(zone.collaboration.members.len(), 1);
            assert_eq!(zone.collaboration.members[0].capabilities, ZoneCapabilities::ALL);
        }
        for action in [
            Permissions::ZONE_TRANSPORT,
            Permissions::ZONE_VOLUME,
            Permissions::ZONE_SEEK,
            Permissions::ZONE_QUEUE_EDIT,
        ] {
            let capability = ZoneCapabilities::try_from(action)?;
            assert_eq!(capability.permissions(), action);
            assert!(capability.allows(action));
            assert!(!capability.allows(Permissions::LIB_STREAM_AUDIO));
            assert!(!ZoneCapabilities::default().allows(action));
        }
        assert!(ZoneCapabilities::try_from(Permissions::LIB_STREAM_AUDIO).is_err());
        Ok(())
    }

    #[test]
    fn zone_shared_membership_details_do_not_restore_exits_or_replace_rejoins() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let host = SecretKey::from([2; 32]).public();
        store.save_peers(&[serde_json::from_value(serde_json::json!({
            "public_key": host, "display_name": "A", "alias": "", "device_type": "Desktop",
            "outbound_trust": "Authorized", "inbound_trust": "Authorized",
            "permissions": Permissions::empty(), "last_seen_ts": 0, "relationship_epoch": 0,
        }))?])?;
        let target = ZoneTarget {
            zone_id: "shared".into(),
            host_endpoint_id: host,
        };
        let first = JoinedZoneTarget {
            target: target.clone(),
            relationship_epoch: 0,
            name: "Room".into(),
            membership_id: Uuid::new_v4(),
            status: JoinedZoneStatus::Joined,
        };
        // An initially absent projection must remain absent after a concurrent
        // join and completed exit, even though an ordinary Option CAS sees ABA.
        let absent_read = store.begin_joined_zone_details_read(target.clone())?;
        let read = store.begin_joined_zone_details_read(target.clone())?;
        store.apply_joined_zone_details(&read, Some((first.membership_id, first.name.clone())))?;
        drop(read);
        store.finish_joined_zone_leave(&target, first.membership_id)?;
        assert_eq!(
            store
                .apply_joined_zone_details(&absent_read, Some((first.membership_id, "Old".into())))
                .unwrap_err()
                .downcast_ref::<ZoneAccessError>(),
            Some(&ZoneAccessError::StaleRevision)
        );
        assert!(store.get_player_config()?.joined_zones.is_empty());
        drop(absent_read);

        let read = store.begin_joined_zone_details_read(target.clone())?;
        store.apply_joined_zone_details(&read, Some((first.membership_id, first.name.clone())))?;
        drop(read);
        let old_success = store.begin_joined_zone_details_read(target.clone())?;
        let old_denial = store.begin_joined_zone_details_read(target.clone())?;
        store.finish_joined_zone_leave(&target, first.membership_id)?;
        let replacement = JoinedZoneTarget {
            membership_id: Uuid::new_v4(),
            ..first.clone()
        };
        let read = store.begin_joined_zone_details_read(target.clone())?;
        store.apply_joined_zone_details(&read, Some((replacement.membership_id, replacement.name.clone())))?;
        drop(read);
        for (read, response) in [
            (&old_success, Some((first.membership_id, "Old".into()))),
            (&old_denial, None),
        ] {
            assert_eq!(
                store
                    .apply_joined_zone_details(read, response)
                    .unwrap_err()
                    .downcast_ref::<ZoneAccessError>(),
                Some(&ZoneAccessError::StaleRevision)
            );
        }
        assert_eq!(store.get_player_config()?.joined_zones, vec![replacement.clone()]);
        drop((old_success, old_denial));

        // A failed selection save must leave the membership available for retry.
        store.select_zone_target(SecretKey::from([3; 32]).public(), target.clone())?;
        let blocked = store.file_path("authority_bundle.json.tmp");
        std::fs::create_dir(&blocked)?;
        assert!(
            store
                .mark_joined_zone_leaving(&target, replacement.membership_id)
                .is_err()
        );
        assert_eq!(store.get_player_config()?.joined_zones, vec![replacement.clone()]);
        std::fs::remove_dir(blocked)?;
        let pending_read = store.begin_joined_zone_details_read(target.clone())?;
        let pending = JoinedZoneTarget {
            status: JoinedZoneStatus::PendingLeave {
                membership_id: replacement.membership_id,
            },
            ..replacement
        };
        store.mark_joined_zone_leaving(&target, pending.membership_id)?;
        assert!(
            store
                .apply_joined_zone_details(&pending_read, Some((pending.membership_id, "Old".into())))
                .is_err()
        );
        assert_eq!(store.get_player_config()?.joined_zones, vec![pending.clone()]);
        drop(pending_read);
        assert!(
            store.joined_zone_reads.is_empty(),
            "completed reads retain no runtime registration"
        );

        let other = ZoneTarget {
            zone_id: "other".into(),
            ..target.clone()
        };
        let other_read = store.begin_joined_zone_details_read(other.clone())?;
        store.finish_joined_zone_leave(&target, pending.membership_id)?;
        store.apply_joined_zone_details(&other_read, Some((Uuid::new_v4(), "Other".into())))?;
        assert_eq!(store.get_player_config()?.joined_zones[0].target, other);
        let joined = store.get_player_config()?.joined_zones.remove(0);
        store.refresh_joined_zone_name(&other, joined.membership_id, "Renamed room")?;
        assert_eq!(
            store.get_player_config()?.joined_zones,
            vec![JoinedZoneTarget {
                name: "Renamed room".into(),
                ..joined.clone()
            }]
        );
        store.mark_joined_zone_leaving(&other, joined.membership_id)?;
        assert!(
            store
                .refresh_joined_zone_name(&other, joined.membership_id, "Late name")
                .is_err()
        );
        let retained = &store.get_player_config()?.joined_zones[0];
        assert_eq!(retained.name, "Renamed room");
        assert!(matches!(retained.status, JoinedZoneStatus::PendingLeave { .. }));
        Ok(())
    }

    #[test]
    fn zone_shared_membership_atomic_output_commit_preserves_acl_and_runtime_saves() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let peer: PeerProfile = serde_json::from_value(serde_json::json!({
            "public_key": SecretKey::from([2; 32]).public(), "display_name": "B", "alias": "",
            "device_type": "Desktop", "outbound_trust": "Authorized", "inbound_trust": "Authorized",
            "permissions": Permissions::empty(), "last_seen_ts": 0, "relationship_epoch": 0,
        }))?;
        store.save_peers(&[peer])?;
        let stale_runtime = config();
        store.save_zone_config(stale_runtime.clone())?;
        let request = store.begin_zone_join(input(true, true, true))?;
        let relation = RemoteZoneDeviceRelation {
            membership: lianyin_share::structs::player_state::RemoteOutputMembership::Member {
                membership_id: request.request_id,
            },
            stable_device_id: crate::music_player::make_remote_device_id(&request.client_endpoint_id, "speaker"),
            owner_endpoint_id: request.client_endpoint_id,
            share_revision: 3,
            resume_epoch_token: ResumeEpochToken::generate(),
            captured_grant_epoch: 7,
        };
        // Failure before rename must publish neither half of the relationship.
        std::fs::create_dir(temp.path().join("zones.json.tmp"))?;
        assert!(
            store
                .commit_remote_zone_relation_if_current(
                    &request.target.zone_id,
                    None,
                    relation.clone(),
                    Some(request.request_id)
                )
                .is_err()
        );
        std::fs::remove_dir(temp.path().join("zones.json.tmp"))?;
        let uncommitted = store.get_zone_config(&request.target.zone_id)?.unwrap();
        assert!(uncommitted.collaboration.members.is_empty());
        assert!(uncommitted.remote_device_relations.is_empty());
        assert!(store.commit_remote_zone_relation_if_current(
            &request.target.zone_id,
            None,
            relation.clone(),
            Some(request.request_id)
        )?);
        let only_edit = ZoneCapabilities::try_from(Permissions::ZONE_QUEUE_EDIT)?;
        store.set_zone_client_capabilities(
            &request.target.zone_id,
            request.client_endpoint_id,
            request.request_id,
            only_edit,
        )?;
        store.save_zone_runtime_config(stale_runtime)?;
        let committed = store.get_zone_config(&request.target.zone_id)?.unwrap();
        assert_eq!(committed.collaboration.members[0].capabilities, only_edit);
        assert_eq!(
            committed.collaboration.joins[0].request.status,
            ZoneJoinStatus::Committed
        );
        assert_eq!(committed.remote_device_relations, vec![relation.clone()]);
        let unavailable = store.record_zone_join_output_result(
            &request.target.zone_id,
            request.request_id,
            lianyin_share::structs::zone_control::ZoneJoinOutputResult::Unavailable,
        )?;
        assert_eq!(unavailable.status, ZoneJoinStatus::Committed);
        assert_eq!(
            unavailable.output_result,
            Some(lianyin_share::structs::zone_control::ZoneJoinOutputResult::Unavailable)
        );
        assert_eq!(
            store.record_zone_join_output_result(
                &request.target.zone_id,
                request.request_id,
                lianyin_share::structs::zone_control::ZoneJoinOutputResult::Ready
            )?,
            unavailable,
            "a duplicate cannot rewrite the original operation result"
        );
        assert_eq!(
            store
                .cancel_zone_join(&request.target.zone_id, request.request_id, request.client_endpoint_id)
                .unwrap_err()
                .downcast_ref::<ZoneAccessError>(),
            Some(&ZoneAccessError::AlreadyCommitted)
        );
        assert_eq!(
            store.remove_zone_client(&request.target.zone_id, request.client_endpoint_id, request.request_id)?,
            vec![relation]
        );
        assert!(
            store
                .remove_zone_client(&request.target.zone_id, request.client_endpoint_id, request.request_id)?
                .is_empty()
        );
        let fresh = store.begin_zone_join(input(false, true, false))?;
        store.decide_zone_join(
            &fresh.target.zone_id,
            fresh.request_id,
            fresh.target.host_endpoint_id,
            ZoneCapabilities::default(),
            true,
        )?;
        assert_eq!(
            store
                .remove_zone_client(&request.target.zone_id, request.client_endpoint_id, request.request_id)
                .unwrap_err()
                .downcast_ref::<ZoneAccessError>(),
            Some(&ZoneAccessError::StaleRevision)
        );
        let pending = store.begin_zone_join(input(true, false, true))?;
        store.recover_zone_joins()?;
        let recovered = store.get_zone_config(&request.target.zone_id)?.unwrap();
        assert_eq!(recovered.collaboration.members[0].membership_id, fresh.request_id);
        assert!(matches!(
            recovered
                .collaboration
                .joins
                .iter()
                .find(|j| j.request.request_id == pending.request_id)
                .unwrap()
                .request
                .status,
            ZoneJoinStatus::Aborted { .. }
        ));
        assert_eq!(
            store
                .cancel_zone_join(&request.target.zone_id, Uuid::new_v4(), request.client_endpoint_id)
                .unwrap_err()
                .downcast_ref::<ZoneAccessError>(),
            Some(&ZoneAccessError::OperationUnknown)
        );
        Ok(())
    }

    #[test]
    fn zone_output_membership_legacy_dependency_requires_committed_exact_output() -> Result<()> {
        use lianyin_share::structs::player_state::RemoteOutputMembership;
        let mut zone = config();
        let request = client_members::begin_join(&mut zone, input(true, true, true), 0)?;
        let linked = RemoteZoneDeviceRelation {
            membership: RemoteOutputMembership::Legacy,
            stable_device_id: crate::music_player::make_remote_device_id(&request.client_endpoint_id, "speaker"),
            owner_endpoint_id: request.client_endpoint_id,
            share_revision: 3,
            resume_epoch_token: ResumeEpochToken::generate(),
            captured_grant_epoch: 7,
        };
        client_members::commit_join(&mut zone, request.request_id, Some(&linked))?;
        let mut unproved = linked.clone();
        unproved.stable_device_id =
            crate::music_player::make_remote_device_id(&request.client_endpoint_id, "old-output-only");
        let mut independent = linked.clone();
        independent.stable_device_id =
            crate::music_player::make_remote_device_id(&request.client_endpoint_id, "new-output-only");
        independent.membership = RemoteOutputMembership::Independent;
        zone.remote_device_relations = vec![linked, unproved.clone(), independent.clone()];
        let mut old_file = serde_json::to_value(zone)?;
        for relation in old_file["remote_device_relations"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .take(2)
        {
            relation.as_object_mut().unwrap().remove("membership");
        }
        let mut restored: ZoneConfig = serde_json::from_value(old_file)?;
        assert_eq!(
            restored.remote_device_relations[0].membership,
            RemoteOutputMembership::Member {
                membership_id: request.request_id
            }
        );
        assert_eq!(restored.remote_device_relations[1], unproved);
        assert_eq!(restored.remote_device_relations[2], independent);
        // Once captured, the dependency survives trimming the operation log.
        restored.collaboration.joins.clear();
        let removed = client_members::remove_member(&mut restored, request.client_endpoint_id, request.request_id)?;
        assert_eq!(removed.len(), 1);
        assert_eq!(
            removed[0].stable_device_id,
            crate::music_player::make_remote_device_id(&request.client_endpoint_id, "speaker")
        );
        assert_eq!(restored.remote_device_relations, vec![unproved, independent]);
        Ok(())
    }
}
