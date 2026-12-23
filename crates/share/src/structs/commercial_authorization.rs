use std::fmt;

use serde::{Deserialize, Serialize};

use super::identity::DeviceType;

pub const COMMERCIAL_AUTHORIZATION_STATE_VERSION: u8 = 1;
pub const COMMERCIAL_CREDENTIAL_AUDIENCE: &str = "lianyin-commercial-capability";
pub const COMMERCIAL_CREDENTIAL_TYPE: &str = "ly-commercial-credential+jws";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialBrowserLoginIntent {
    SignIn,
    SignInAndActivate,
    UseOtherAccount,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialEnvironment {
    Development,
    Staging,
    Production,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialCapability {
    CommercialCrossDeviceV1,
}

/// This process has verified a peer's credential on an authenticated connection.
///
/// This is deliberately not serializable. Qualification belongs to the current
/// app run and must not become persisted or transferable authority.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedPeerRun {
    pub remote_device_pk: [u8; 32],
    pub local_run_nonce: [u8; 32],
    pub remote_run_nonce: [u8; 32],
    pub local_credential_fingerprint: [u8; 32],
    pub remote_credential_fingerprint: [u8; 32],
    pub capability: CommercialCapability,
    pub local_snapshot_generation: u64,
}

/// Public, unauthenticated LAN discovery projection.
///
/// This is deliberately separate from `DiscoveredClientInfo`: discovery
/// metadata is untrusted and must not imply a Peer, relationship, permission,
/// account, or commercial entitlement.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DiscoveryCandidateInfo {
    pub endpoint_id: String,
    pub display_name: String,
    pub device_type: Option<DeviceType>,
    pub is_reachable: bool,
    pub last_seen_ts: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    License,
    TimeBound,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialStatus {
    Issuing,
    Active,
    Superseded,
    ConfirmedInvalid,
    Deleted,
}

impl CredentialStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Superseded | Self::ConfirmedInvalid | Self::Deleted)
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub struct AssociationBinding {
    pub id: [u8; 16],
    pub generation: u64,
}

impl fmt::Debug for AssociationBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AssociationBinding")
            .field("binding", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommercialPlatformSession {
    /// Opaque service-issued Account scope reference. It is never derived from
    /// or substituted with a Logto subject.
    pub account_ref: String,
    pub session_generation: String,
    pub access_token: String,
    pub expires_at: u64,
}

impl fmt::Debug for CommercialPlatformSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommercialPlatformSession")
            .field("session", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommercialPlatformSessionUpdateOutcome {
    Applied,
    IgnoredSameGeneration,
    DroppedStaleGeneration,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommercialDeviceBinding {
    /// Service-issued Account scope that explicitly enabled this device.
    pub account_ref: String,
    pub device_pk: [u8; 32],
    pub association: AssociationBinding,
}

impl fmt::Debug for CommercialDeviceBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommercialDeviceBinding")
            .field("binding", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct StoredCommercialCredential {
    pub compact_jws: String,
    pub credential_id: String,
    pub jti: String,
    pub space_device_id: String,
    pub kind: CredentialKind,
    pub rights_id: String,
    pub authority_ref: String,
    pub authority_revision: String,
    pub status_authority_revision: String,
    pub device_pk: [u8; 32],
    pub association: AssociationBinding,
    pub status: CredentialStatus,
}

impl fmt::Debug for StoredCommercialCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredCommercialCredential")
            .field("credential", &"[REDACTED]")
            .field("kind", &self.kind)
            .field("status", &self.status)
            .finish()
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct StickyCredentialTerminal {
    pub jti: String,
    pub authority_ref: String,
    pub authority_revision: String,
    pub device_pk: [u8; 32],
    pub association: AssociationBinding,
    pub status: CredentialStatus,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommercialCredentialStatusUpdate {
    pub jti: String,
    pub authority_ref: String,
    pub association: AssociationBinding,
    pub authority_revision: String,
    pub status: CredentialStatus,
}

impl fmt::Debug for StickyCredentialTerminal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StickyCredentialTerminal")
            .field("credential", &"[REDACTED]")
            .field("status", &self.status)
            .finish()
    }
}

impl fmt::Debug for CommercialCredentialStatusUpdate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommercialCredentialStatusUpdate")
            .field(
                "status",
                &match self.status {
                    CredentialStatus::Issuing => "issuing",
                    CredentialStatus::Active => "active",
                    CredentialStatus::Superseded => "superseded",
                    CredentialStatus::ConfirmedInvalid => "confirmed_invalid",
                    CredentialStatus::Deleted => "deleted",
                },
            )
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommercialCredentialStatusUpdateOutcome {
    Applied,
    IgnoredSameAuthorityRevision,
    DroppedStaleAuthorityRevision,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatusV2 {
    Active,
    Deleting,
    Deleted,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AccountViewV2 {
    pub account_ref: String,
    pub session_generation: String,
    pub status: AccountStatusV2,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EntitlementViewV2 {
    pub rights_id: String,
    pub status: EntitlementStatusV2,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntitlementStatusV2 {
    Active,
    Absent,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TrialViewV2 {
    pub trial_grant_id: String,
    pub offer_id: String,
    pub starts_at: u64,
    pub ends_at: u64,
    pub status: TrialStatusV2,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrialStatusV2 {
    Active,
    Expired,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffectiveRightsV2 {
    Founder {
        rights_id: String,
        device_limit: u8,
    },
    Trial {
        rights_id: String,
        device_limit: u8,
        starts_at: u64,
        ends_at: u64,
        trial_grant_id: String,
    },
    None {
        device_limit: u8,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DeviceQuotaV2 {
    pub active: u8,
    pub limit: u8,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SpaceDeviceViewV2 {
    pub space_device_id: String,
    pub association_generation: String,
    pub quota_class: DeviceQuotaClassV2,
    pub status: SpaceDeviceStatusV2,
    pub revision: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceQuotaClassV2 {
    Permanent,
    Trial,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceDeviceStatusV2 {
    Active,
    Dormant,
    Deleted,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CredentialViewV2 {
    pub credential_id: String,
    pub space_device_id: String,
    pub authority_ref: String,
    pub status: CredentialStatus,
    pub authority_rev: String,
    pub association_generation: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChannelSourceViewV2 {
    pub source_id: String,
    pub channel: String,
    pub status: ChannelSourceStatusV2,
    pub source_revision: String,
    pub attempt_sequence: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelSourceStatusV2 {
    PendingVerification,
    Active,
    PendingReview,
    ConfirmedInvalid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommercialAuthorizationProjectionV2 {
    pub authorization_projection_revision: String,
    pub account: AccountViewV2,
    pub entitlement: Option<EntitlementViewV2>,
    pub trial: Option<TrialViewV2>,
    pub effective_rights: EffectiveRightsV2,
    pub device_quota: DeviceQuotaV2,
    pub devices: Vec<SpaceDeviceViewV2>,
    pub credentials: Vec<CredentialViewV2>,
    pub sources: Vec<ChannelSourceViewV2>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialSessionView {
    SignedOut,
    SignedIn,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialAccessView {
    LocalOnly,
    AvailableToEnable,
    Active,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialTierView {
    None,
    Trial,
    Founder,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialPrimaryAction {
    SignIn,
    StartTrial,
    OpenEntitlements,
    OpenAccountCenter,
    EnableCurrent,
    None,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialPageKind {
    AccountCenter,
    Entitlements,
    Devices,
    AccountDeletion,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommercialDeviceQuotaView {
    pub active: u8,
    pub limit: u8,
}

/// Stable, deliberately small client/UI projection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommercialAuthorizationView {
    pub session: CommercialSessionView,
    pub access: CommercialAccessView,
    pub tier: CommercialTierView,
    pub trial_expires_at: Option<u64>,
    pub current_device_enabled: bool,
    pub device_quota: Option<CommercialDeviceQuotaView>,
    pub online_required_for_account_actions: bool,
    pub has_local_account_scope: bool,
    pub primary_action: CommercialPrimaryAction,
}

impl CommercialAuthorizationView {
    pub fn should_show_account_switch_reminder(&self) -> bool {
        self.session == CommercialSessionView::SignedOut && self.has_local_account_scope
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CommercialAuthorizationMutationOutcome {
    Complete { authorization: CommercialAuthorizationView },
    ConflictRefreshed { authorization: CommercialAuthorizationView },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CommercialLoginStartOutcome {
    Complete { authorization: CommercialAuthorizationView },
    ActivationFailed { authorization: CommercialAuthorizationView },
    CancelledByRefresh,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialCurrentLoginState {
    Idle,
    Pending,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CommercialLoginRefreshOutcome {
    Current { authorization: CommercialAuthorizationView },
    Cancelled { authorization: CommercialAuthorizationView },
}

/// Public projection of an in-memory OIDC Device Authorization Grant attempt.
/// Provider credentials and token responses deliberately never cross the
/// backend Invoke boundary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommercialDeviceLoginStart {
    pub attempt_id: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: Option<String>,
    pub expires_at: u64,
    pub poll_interval_seconds: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CommercialDeviceLoginPoll {
    Pending { poll_interval_seconds: u64 },
    Complete { authorization: CommercialAuthorizationView },
    AccessDenied,
    Expired,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommercialAuthorizationState {
    pub version: u8,
    pub platform_session: Option<CommercialPlatformSession>,
    pub binding: Option<CommercialDeviceBinding>,
    pub projection: Option<CommercialAuthorizationProjectionV2>,
    pub credential: Option<StoredCommercialCredential>,
    pub sticky_credential_terminal: Option<StickyCredentialTerminal>,
}

impl fmt::Debug for CommercialAuthorizationState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommercialAuthorizationState")
            .field("platform_session", &self.platform_session.as_ref().map(|_| "present"))
            .field("binding", &self.binding.as_ref().map(|_| "present"))
            .field("projection", &self.projection.as_ref().map(|_| "present"))
            .field(
                "credential_kind",
                &self.credential.as_ref().map(|credential| credential.kind),
            )
            .field(
                "credential_status",
                &self.credential.as_ref().map(|credential| credential.status),
            )
            .field(
                "sticky_terminal_status",
                &self.sticky_credential_terminal.as_ref().map(|terminal| terminal.status),
            )
            .finish()
    }
}

impl Default for CommercialAuthorizationState {
    fn default() -> Self {
        Self {
            version: COMMERCIAL_AUTHORIZATION_STATE_VERSION,
            platform_session: None,
            binding: None,
            projection: None,
            credential: None,
            sticky_credential_terminal: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommercialAuthorizationReplaceOutcome {
    Replaced,
    IgnoredSameRevision,
    DroppedStaleRevision,
}

#[cfg(test)]
mod tests {
    use super::{
        AssociationBinding, CommercialAccessView, CommercialAuthorizationView, CommercialCurrentLoginState,
        CommercialLoginRefreshOutcome, CommercialLoginStartOutcome, CommercialPlatformSession, CommercialPrimaryAction,
        CommercialSessionView, CommercialTierView, CredentialKind, CredentialStatus, StoredCommercialCredential,
    };

    fn signed_out_view() -> CommercialAuthorizationView {
        CommercialAuthorizationView {
            session: CommercialSessionView::SignedOut,
            access: CommercialAccessView::LocalOnly,
            tier: CommercialTierView::None,
            trial_expires_at: None,
            current_device_enabled: false,
            device_quota: None,
            online_required_for_account_actions: true,
            has_local_account_scope: false,
            primary_action: CommercialPrimaryAction::SignIn,
        }
    }

    #[test]
    fn commercial_account_switch_reminder_projection_is_gated() {
        fn view(
            session: CommercialSessionView,
            access: CommercialAccessView,
            has_local_account_scope: bool,
        ) -> CommercialAuthorizationView {
            CommercialAuthorizationView {
                session,
                access,
                tier: CommercialTierView::None,
                trial_expires_at: None,
                current_device_enabled: false,
                device_quota: None,
                online_required_for_account_actions: true,
                has_local_account_scope,
                primary_action: CommercialPrimaryAction::SignIn,
            }
        }

        assert!(
            view(CommercialSessionView::SignedOut, CommercialAccessView::Active, true)
                .should_show_account_switch_reminder()
        );
        assert!(
            view(CommercialSessionView::SignedOut, CommercialAccessView::LocalOnly, true,)
                .should_show_account_switch_reminder()
        );
        assert!(
            view(
                CommercialSessionView::SignedOut,
                CommercialAccessView::AvailableToEnable,
                true,
            )
            .should_show_account_switch_reminder()
        );
        assert!(
            !view(CommercialSessionView::SignedOut, CommercialAccessView::LocalOnly, false,)
                .should_show_account_switch_reminder()
        );
        assert!(
            !view(CommercialSessionView::SignedIn, CommercialAccessView::Active, true)
                .should_show_account_switch_reminder()
        );
    }

    #[test]
    fn commercial_current_login_outcomes_roundtrip_without_attempt_or_security_fields() {
        let starts = [
            CommercialLoginStartOutcome::Complete {
                authorization: signed_out_view(),
            },
            CommercialLoginStartOutcome::CancelledByRefresh,
        ];
        let refreshes = [
            CommercialLoginRefreshOutcome::Current {
                authorization: signed_out_view(),
            },
            CommercialLoginRefreshOutcome::Cancelled {
                authorization: signed_out_view(),
            },
        ];
        let mut values = Vec::new();
        for outcome in starts {
            let value = serde_json::to_value(&outcome).expect("serialize login start outcome");
            let decoded: CommercialLoginStartOutcome =
                serde_json::from_value(value.clone()).expect("deserialize login start outcome");
            assert_eq!(decoded, outcome);
            values.push(value);
        }
        for outcome in refreshes {
            let value = serde_json::to_value(&outcome).expect("serialize login refresh outcome");
            let decoded: CommercialLoginRefreshOutcome =
                serde_json::from_value(value.clone()).expect("deserialize login refresh outcome");
            assert_eq!(decoded, outcome);
            values.push(value);
        }

        for value in values {
            let encoded = value.to_string();
            for forbidden in [
                "attempt",
                "url",
                "code",
                "token",
                "state",
                "nonce",
                "verifier",
                "subject",
                "account_ref",
            ] {
                assert!(!encoded.contains(forbidden), "public login outcome leaked {forbidden}");
            }
        }
    }

    #[test]
    fn commercial_current_login_state_is_only_idle_or_pending() {
        assert_eq!(
            serde_json::to_string(&CommercialCurrentLoginState::Idle).unwrap(),
            "\"idle\""
        );
        assert_eq!(
            serde_json::to_string(&CommercialCurrentLoginState::Pending).unwrap(),
            "\"pending\""
        );
        assert!(serde_json::from_str::<CommercialCurrentLoginState>("\"complete\"").is_err());
    }

    #[test]
    fn sensitive_commercial_values_are_redacted_from_debug_output() {
        let session = CommercialPlatformSession {
            account_ref: "account-ref".into(),
            session_generation: "1".into(),
            access_token: "secret-access-token".into(),
            expires_at: 42,
        };
        let credential = StoredCommercialCredential {
            compact_jws: "secret.compact.jws".into(),
            credential_id: "credential-id".into(),
            jti: "credential-id".into(),
            space_device_id: "space-device-id".into(),
            kind: CredentialKind::License,
            rights_id: "founder_1x".into(),
            authority_ref: "authority-ref".into(),
            authority_revision: "1".into(),
            status_authority_revision: "1".into(),
            device_pk: [7; 32],
            association: AssociationBinding {
                id: [8; 16],
                generation: 1,
            },
            status: CredentialStatus::Active,
        };

        let session_debug = format!("{session:?}");
        assert!(session_debug.contains("[REDACTED]"));
        assert!(!session_debug.contains("secret-access-token"));
        let credential_debug = format!("{credential:?}");
        assert!(credential_debug.contains("[REDACTED]"));
        assert!(!credential_debug.contains("secret.compact.jws"));
    }
}

/// Stable outcomes shared by the assisted-activation UI and its P2P routes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistedActivationFailure {
    Cancelled,
    ReceivingDisabled,
    RateLimited,
    Refused,
    Busy,
    Blocked,
    Unsupported,
    RemoteRejected,
    LoginFailed,
    SessionExpired,
    NoRights,
    QuotaExceeded,
    Conflict,
    Timeout,
    TransportFailed,
    InvalidDelivery,
    SaveFailed,
    InvalidRequest,
}

impl fmt::Display for AssistedActivationFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "assisted activation: {self:?}")
    }
}

impl std::error::Error for AssistedActivationFailure {}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistedActivationRole {
    Recipient,
    Helper,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistedActivationPhase {
    Waiting,
    AccountRequired,
    ConfirmAccount,
    Processing,
    CredentialSent,
    Installed,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AssistedActivationOperationView {
    pub operation_id: uuid::Uuid,
    pub endpoint_id: String,
    pub display_name: String,
    pub role: AssistedActivationRole,
    pub phase: AssistedActivationPhase,
    /// Unix seconds; presentation only. The owner enforces its local deadline.
    pub deadline: u64,
    pub account_ref: Option<String>,
    pub failure: Option<AssistedActivationFailure>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AssistedActivationView {
    /// Monotonic within this manager lifetime, for Get/Emit ordering.
    pub revision: u64,
    /// Ordinary or assisted activation of this device owns the shared slot.
    pub local_activation_in_progress: bool,
    pub outgoing: Option<AssistedActivationOperationView>,
    pub incoming: Option<AssistedActivationOperationView>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistedActivationAccountChoice {
    CurrentSession,
    TemporaryLogin,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum AssistedActivationDecision {
    Reject,
    Confirm { account_ref: String },
}
