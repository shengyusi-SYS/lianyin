//! Shared Zone contracts. Membership grants viewing; action capabilities are
//! independent of pairing permissions and of physical output membership.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

use super::{
    permission::Permissions,
    player_state::{DeviceId, RemoteZoneDeviceRelation, ZoneId},
};
use crate::EndpointId;

mod media;
pub use media::*;

mod snapshots;
pub use snapshots::*;

mod commands;
pub use commands::*;

mod edit;
pub use edit::*;
mod queue;
pub use queue::*;
mod workspace;
pub use workspace::*;

pub const ZONE_SHARING_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneDirectory {
    pub schema_version: u32,
    pub zones: Vec<ZoneSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneSummary {
    pub target: ZoneTarget,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneMemberDetails {
    pub target: ZoneTarget,
    pub revision: u64,
    pub info: super::player_state::ZoneInfo,
    /// Names keyed by the Zone host's full output device ID; missing means unknown.
    #[serde(default)]
    pub output_device_names: HashMap<DeviceId, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub output_levels: HashMap<DeviceId, u8>,
    /// Only included for the host editing its own outputs.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub output_channels: super::player_state::ZoneOutputChannels,
    pub members: Vec<ZoneClientMembership>,
    /// Host can manage requests; a remote viewer sees only their own requests.
    pub joins: Vec<ZoneJoinRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneJoinDecision {
    pub accept: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneLeaveRequest {
    pub membership_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneProviderConsentRequest {
    pub schema_version: u32,
    pub request: ZoneJoinRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneDeviceJoinContext {
    pub target: ZoneTarget,
    pub request_id: Uuid,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DeviceZoneJoinPolicy {
    pub require_zone_membership: bool,
    pub allow_provider_join_zone: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceZoneUsage {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<ZoneTarget>,
    pub zones: Vec<ZoneSummary>,
    pub unavailable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ZoneOutputJoinOutcome {
    ProviderJoinConsentRequired,
    Attached,
    Pending(ZoneJoinRequest),
    JoinedOutputUnavailable(ZoneJoinRequest),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ZoneTarget {
    pub zone_id: ZoneId,
    pub host_endpoint_id: EndpointId,
}

#[cfg(test)]
pub(crate) fn test_target(zone_id: impl Into<String>) -> ZoneTarget {
    ZoneTarget {
        zone_id: zone_id.into(),
        host_endpoint_id: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
            .parse()
            .unwrap(),
    }
}

/// Reuses the existing action identifiers without inheriting global pairing
/// roles or their UI dependencies. Empty means a view-only member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "Permissions", into = "Permissions")]
pub struct ZoneCapabilities(Permissions);

impl ZoneCapabilities {
    pub const ALL: Self = Self(Self::CONTROL_AND_EDIT.0.union(Permissions::ZONE_OVERLAY));
    pub const CONTROL_AND_EDIT: Self = Self(Permissions::from_bits_retain(
        Permissions::ZONE_TRANSPORT.bits()
            | Permissions::ZONE_VOLUME.bits()
            | Permissions::ZONE_SEEK.bits()
            | Permissions::ZONE_QUEUE_EDIT.bits(),
    ));

    pub fn allows(self, action: Permissions) -> bool {
        Self::ALL.0.contains(action) && self.0.contains(action)
    }

    pub fn permissions(self) -> Permissions {
        self.0
    }
}

impl TryFrom<Permissions> for ZoneCapabilities {
    type Error = ZoneAccessError;

    fn try_from(value: Permissions) -> Result<Self, Self::Error> {
        if !Self::ALL.0.contains(value) {
            return Err(ZoneAccessError::InvalidRequest);
        }
        Ok(Self(value))
    }
}

impl From<ZoneCapabilities> for Permissions {
    fn from(value: ZoneCapabilities) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneClientMembership {
    pub endpoint_id: EndpointId,
    pub relationship_epoch: u64,
    /// Changes on rejoin, so a delayed decision cannot restore an old membership.
    pub membership_id: Uuid,
    pub capabilities: ZoneCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneJoinOutput {
    /// Stable device identity as seen by the provider (without a remote prefix).
    pub device_id: DeviceId,
    pub share_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneJoinAbortReason {
    Declined,
    Cancelled,
    Restarted,
    RelationChanged,
    PreparationFailed,
    NoLongerAvailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ZoneJoinStatus {
    AwaitingConsent,
    Preparing,
    Committed,
    Aborted { reason: ZoneJoinAbortReason },
}

impl ZoneJoinStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Committed | Self::Aborted { .. })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZonePeerPolicy {
    pub auto_accept: bool,
    pub auto_approve: bool,
    pub initial_capabilities: ZoneCapabilities,
}

/// Public progress only: no device resume token or session capability is exposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneJoinOutputResult {
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneJoinRequest {
    #[serde(default)]
    pub invitation: bool,
    #[serde(default)]
    pub initial_capabilities: ZoneCapabilities,
    pub request_id: Uuid,
    pub target: ZoneTarget,
    pub zone_name: String,
    pub client_endpoint_id: EndpointId,
    pub output: Option<ZoneJoinOutput>,
    pub host_consented: bool,
    pub client_consented: bool,
    pub status: ZoneJoinStatus,
    /// Outcome of this join's post-commit output preparation, not live health.
    #[serde(default)]
    pub output_result: Option<ZoneJoinOutputResult>,
}

impl ZoneJoinRequest {
    pub fn needs_decision(&self, viewer: EndpointId) -> bool {
        self.status == ZoneJoinStatus::AwaitingConsent
            && ((viewer == self.target.host_endpoint_id && !self.host_consented)
                || (viewer == self.client_endpoint_id && !self.client_consented))
    }

    pub fn can_withdraw(&self, viewer: EndpointId) -> bool {
        self.status == ZoneJoinStatus::AwaitingConsent
            && ((viewer == self.target.host_endpoint_id && self.host_consented && !self.client_consented)
                || (viewer == self.client_endpoint_id && self.client_consented && !self.host_consented))
    }

    pub fn is_pending(&self) -> bool {
        !self.status.is_terminal()
            || (self.status == ZoneJoinStatus::Committed && self.output.is_some() && self.output_result.is_none())
    }
}

/// Host-owned compare-and-commit inputs, stored with the Zone, never returned
/// by the member-details or join-status endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedZoneJoin {
    /// Recovery approval must continue through AutomaticResume, never ExplicitBind.
    #[serde(default)]
    pub automatic_resume: bool,
    pub request: ZoneJoinRequest,
    pub relationship_epoch: u64,
    pub expected_member_id: Option<Uuid>,
    pub expected_output: Option<RemoteZoneDeviceRelation>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneCollaborationConfig {
    pub revision: u64,
    pub members: Vec<ZoneClientMembership>,
    pub joins: Vec<PersistedZoneJoin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JoinedZoneStatus {
    Joined,
    PendingLeave { membership_id: Uuid },
}

/// Local navigation/reconnection state; this record never grants membership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinedZoneTarget {
    pub target: ZoneTarget,
    /// This client's existing pairing incarnation with the host.
    pub relationship_epoch: u64,
    pub name: String,
    pub membership_id: Uuid,
    pub status: JoinedZoneStatus,
}

/// Provider keeps the exact decision until it can settle the host's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneProviderConsent {
    pub request: ZoneJoinRequest,
    /// Provider-local pairing incarnation; never supplied by the host.
    pub relationship_epoch: u64,
    pub accepted: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum ZoneAccessError {
    #[error("invalid Zone request")]
    InvalidRequest,
    #[error("client is not a member of this Zone")]
    NotMember,
    #[error("Zone capability denied")]
    CapabilityDenied,
    #[error("Zone no longer exists")]
    ZoneGone,
    #[error("Zone operation is unknown or no longer retained")]
    OperationUnknown,
    #[error("Zone membership or output changed")]
    StaleRevision,
    #[error("Zone join already committed")]
    AlreadyCommitted,
    #[error("Zone operation conflicts with the current state")]
    Conflict,
    #[error("Zone host is unavailable")]
    HostUnavailable,
    #[error("peer does not support Zone sharing")]
    Unsupported,
}
