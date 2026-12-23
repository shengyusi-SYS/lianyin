//! AppDb facade for the existing Zone configuration transaction.

use super::read_leases::{ReadLease, ReadLeases};
use super::*;
use crate::music_player::client_members::BeginZoneJoin;
use lianyin_share::structs::zone_control::ZoneTarget;
use lianyin_share::{
    EndpointId,
    structs::zone_control::{JoinedZoneTarget, ZoneCapabilities, ZoneJoinRequest, ZoneProviderConsent},
};

pub(super) type JoinedZoneReadRegistry = ReadLeases<ZoneTarget>;

pub(crate) struct JoinedZoneDetailsRead {
    pub(super) target: ZoneTarget,
    pub(super) relationship_epoch: u64,
    pub(super) expected: Option<JoinedZoneTarget>,
    pub(super) lease: ReadLease<ZoneTarget>,
}

impl AppDb {
    pub(crate) fn zone_control_member(
        &self,
        zone_id: &ZoneId,
        client: EndpointId,
    ) -> Result<lianyin_share::structs::zone_control::ZoneClientMembership> {
        self.json.zone_control_member(zone_id, client)
    }
    pub(crate) fn zone_peer_relationship_epoch(&self, client: EndpointId) -> Result<u64> {
        self.json.zone_peer_relationship_epoch(client)
    }

    pub(crate) fn abort_zone_joins_before_relationship(&self, client: EndpointId, before_epoch: u64) -> Result<()> {
        self.json.abort_zone_joins_before_relationship(client, before_epoch)
    }
    pub(crate) fn begin_zone_join(&self, input: BeginZoneJoin) -> Result<ZoneJoinRequest> {
        self.json.begin_zone_join(input)
    }

    pub(crate) fn decide_zone_join(
        &self,
        zone_id: &ZoneId,
        request_id: uuid::Uuid,
        caller: EndpointId,
        initial_capabilities: lianyin_share::structs::zone_control::ZoneCapabilities,
        accept: bool,
    ) -> Result<ZoneJoinRequest> {
        self.json
            .decide_zone_join(zone_id, request_id, caller, initial_capabilities, accept)
    }

    pub(crate) fn cancel_zone_join(
        &self,
        zone_id: &ZoneId,
        request_id: uuid::Uuid,
        caller: EndpointId,
    ) -> Result<ZoneJoinRequest> {
        self.json.cancel_zone_join(zone_id, request_id, caller)
    }

    pub(crate) fn set_zone_client_capabilities(
        &self,
        zone_id: &ZoneId,
        client: EndpointId,
        membership_id: uuid::Uuid,
        capabilities: ZoneCapabilities,
    ) -> Result<()> {
        self.json
            .set_zone_client_capabilities(zone_id, client, membership_id, capabilities)
    }

    pub(crate) fn remove_zone_client(
        &self,
        zone_id: &ZoneId,
        client: EndpointId,
        membership_id: uuid::Uuid,
    ) -> Result<Vec<RemoteZoneDeviceRelation>> {
        self.json.remove_zone_client(zone_id, client, membership_id)
    }

    pub(crate) fn recover_zone_joins(&self) -> Result<()> {
        self.json.recover_zone_joins()
    }

    pub(crate) fn record_zone_join_output_result(
        &self,
        zone_id: &ZoneId,
        request_id: uuid::Uuid,
        result: lianyin_share::structs::zone_control::ZoneJoinOutputResult,
    ) -> Result<ZoneJoinRequest> {
        self.json.record_zone_join_output_result(zone_id, request_id, result)
    }

    pub(crate) fn begin_joined_zone_details_read(
        &self,
        target: lianyin_share::structs::zone_control::ZoneTarget,
    ) -> Result<JoinedZoneDetailsRead> {
        self.json.begin_joined_zone_details_read(target)
    }

    pub(crate) fn apply_joined_zone_details(
        &self,
        read: &JoinedZoneDetailsRead,
        member: Option<(uuid::Uuid, String)>,
    ) -> Result<()> {
        self.json.apply_joined_zone_details(read, member)
    }

    pub(crate) fn finish_joined_zone_leave(
        &self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
        membership_id: uuid::Uuid,
    ) -> Result<()> {
        self.json.finish_joined_zone_leave(target, membership_id)
    }

    pub(crate) fn refresh_joined_zone_name(
        &self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
        membership_id: uuid::Uuid,
        name: &str,
    ) -> Result<()> {
        self.json.refresh_joined_zone_name(target, membership_id, name)
    }

    pub(crate) fn mark_joined_zone_leaving(
        &self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
        membership_id: uuid::Uuid,
    ) -> Result<Option<AuthorityCommitResult>> {
        self.json.mark_joined_zone_leaving(target, membership_id)
    }

    pub(crate) fn set_zone_peer_policy(
        &self,
        peer: EndpointId,
        policy: lianyin_share::structs::zone_control::ZonePeerPolicy,
    ) -> Result<()> {
        self.json.set_zone_peer_policy(peer, policy)
    }

    pub(crate) fn save_zone_provider_consent(&self, consent: ZoneProviderConsent) -> Result<ZoneJoinRequest> {
        self.json.save_zone_provider_consent(consent)
    }
}
