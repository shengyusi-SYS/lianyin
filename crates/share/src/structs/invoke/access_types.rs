//! 访问控制和设备配对相关的 Invoke 类型

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::structs::{
    commercial_authorization::DiscoveryCandidateInfo,
    identity::DeviceType,
    invoke::management::DiscoveredClientInfo,
    network_policy::NetworkPolicy,
    permission::{DeviceRole, Permissions, UserRelation},
};

/// 向远端发送访问请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendAccessRequestInvoke {
    pub endpoint_id: String,
    pub message: Option<String>,
    pub requested_role: DeviceRole,
    pub requested_relation: UserRelation,
}

/// 普通访问请求的预期业务结果。
///
/// 这些结果表示远端已返回明确 HTTP 业务状态，不属于 transport/protocol 错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SendAccessRequestReturn {
    Admitted,
    RateLimited,
    Busy,
    Conflict,
    Forbidden,
}

/// 审批访问请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApproveAccessRequestInvoke {
    pub request_id: uuid::Uuid,
    pub custom_permissions: Option<Permissions>,
    pub device_role: DeviceRole,
    pub user_relation: UserRelation,
}

/// 拒绝访问请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RejectAccessRequestInvoke {
    pub request_id: uuid::Uuid,
}

/// 撤回本端仍在等待的普通访问请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelAccessRequestInvoke {
    pub endpoint_id: String,
    pub request_id: uuid::Uuid,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CancelAccessRequestReturn {
    /// 仅在对方确认撤回且本次移除对应待办时为真。待办已结束时幂等返回 false。
    pub cancelled: bool,
}

/// 撤回远端访问权限
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeAccessInvoke {
    pub endpoint_id: String,
}

/// 放弃对方授予本端的 inbound access grant，并请求 owner 收敛撤权。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelinquishInboundAccessInvoke {
    pub endpoint_id: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RelinquishInboundAccessReturn {
    /// 本机是否已移除授权并登记通知对方的操作。对方处理进度由关系同步负责。
    pub relinquished: bool,
}

/// 屏蔽 peer。Bound peer 会先按复合语义解除绑定，再写入 Blocked tombstone。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockPeerInvoke {
    pub endpoint_id: String,
}

/// Only transitions a currently blocked peer back to unknown.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnblockPeerInvoke {
    pub endpoint_id: String,
}

/// 更新远端权限
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePermissionsInvoke {
    pub endpoint_id: String,
    pub permissions: Permissions,
    pub device_role: Option<DeviceRole>,
    pub user_relation: Option<UserRelation>,
}

/// 更新网络策略
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateNetworkPolicyInvoke {
    pub policy: NetworkPolicy,
}

// ── 发现设备与配对 ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindDeviceInvoke {
    pub operation_id: uuid::Uuid,
    pub target: FindDeviceTarget,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FindDeviceTarget {
    Endpoint {
        endpoint_id: String,
        direct_address: Option<SocketAddr>,
    },
    Address(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FoundDevice {
    Candidate(DiscoveryCandidateInfo),
    Peer(DiscoveredClientInfo),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FindDeviceFailure {
    InvalidTarget,
    LocalDevice,
    NetworkUnavailable,
    NotFound,
    Cancelled,
}

pub type FindDeviceReturn = Result<FoundDevice, FindDeviceFailure>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelFindDeviceInvoke {
    pub operation_id: uuid::Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitiatePairingInvoke {
    pub target_endpoint_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_address: Option<SocketAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InitiatePairingReturn {
    Started { session: PairingSessionRef },
    ConvergedAsResponder { session: PairingSessionRef },
    AlreadyBound,
    RateLimited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PairingSessionRef {
    pub request_id: uuid::Uuid,
    pub pairing_session_id: uuid::Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetPairingStatusInvoke {
    pub endpoint_id: String,
    pub session: PairingSessionRef,
}

pub type GetPairingStatusReturn = Option<PairingStatus>;

pub type ConfirmPairingInvoke = GetPairingStatusInvoke;
pub type ConfirmPairingReturn = ();
pub type ContinuePairingInvoke = GetPairingStatusInvoke;
pub type ContinuePairingReturn = PairingSessionRef;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingStatus {
    Connecting,
    SendingRequest,
    AwaitingComparison,
    CompareCodes,
    WaitingForPeer,
    Finishing,
    Bound,
    Failed {
        stage: PairingStage,
        reason: PairingFailure,
        recovery: PairingRecovery,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingStage {
    Connect,
    Qualification,
    Request,
    Reveal,
    Confirmation,
    SaveLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingFailure {
    Unavailable,
    ActivationRequired,
    Rejected,
    ConfirmationUnknown,
    InvalidConfirmation,
    SaveFailed,
    Expired,
    Superseded,
    Cancelled,
    RateLimited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingRecovery {
    Retry,
    Restart,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelPairingInvoke {
    pub endpoint_id: String,
    pub request_id: uuid::Uuid,
    pub pairing_session_id: uuid::Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PairingEndReason {
    Cancelled,
    Timeout,
    Rejected,
    /// P2P 路径不可达（QUIC path abandoned / 网络不通），与 Rejected 区分
    Unreachable,
    /// 已收到对方配对请求或本端已有配对流程，当前发起被禁止
    Superseded,
    /// 内部错误（如本地数据库保存失败）
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PendingRequestKind {
    AccessRequestIncoming {
        requested_role: DeviceRole,
        requested_relation: UserRelation,
    },
    AccessRequestOutgoing {
        requested_role: DeviceRole,
        requested_relation: UserRelation,
    },
    PairingInitiator {
        pairing_session_id: uuid::Uuid,
        comparison: PairingComparisonView,
    },
    PairingResponder {
        pairing_session_id: uuid::Uuid,
        comparison: PairingComparisonView,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingComparisonView {
    pub code: Option<String>,
    pub status: PairingStatus,
    pub locally_confirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PendingCounterpartyDisplay {
    Resolving,
    Resolved {
        display_name: String,
        device_type: DeviceType,
    },
    TemporarilyUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingRequestInfo {
    pub request_id: uuid::Uuid,
    pub endpoint_id: String,
    pub counterparty_display: PendingCounterpartyDisplay,
    pub message: Option<String>,
    pub elapsed_secs: u64,
    pub kind: PendingRequestKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetPendingRequestsReturn {
    pub requests: Vec<PendingRequestInfo>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_counterparty_display_serde_roundtrip_preserves_state_payload() {
        let cases = [
            (PendingCounterpartyDisplay::Resolving, serde_json::json!("Resolving")),
            (
                PendingCounterpartyDisplay::Resolved {
                    display_name: "Kitchen Speaker".to_string(),
                    device_type: DeviceType::HeadlessService,
                },
                serde_json::json!({
                    "Resolved": {
                        "display_name": "Kitchen Speaker",
                        "device_type": "HeadlessService"
                    }
                }),
            ),
            (
                PendingCounterpartyDisplay::TemporarilyUnavailable,
                serde_json::json!("TemporarilyUnavailable"),
            ),
        ];

        for (display, expected_wire) in cases {
            let wire = serde_json::to_value(&display).expect("serialize pending display");
            assert_eq!(wire, expected_wire);
            assert_eq!(
                serde_json::from_value::<PendingCounterpartyDisplay>(wire).expect("deserialize pending display"),
                display
            );
        }
    }

    #[test]
    fn pending_access_direction_serde_roundtrip() {
        let incoming = PendingRequestKind::AccessRequestIncoming {
            requested_role: DeviceRole::Library,
            requested_relation: UserRelation::Friend,
        };
        let outgoing = PendingRequestKind::AccessRequestOutgoing {
            requested_role: DeviceRole::Library,
            requested_relation: UserRelation::Friend,
        };

        let incoming_wire = serde_json::to_value(&incoming).expect("serialize incoming access pending");
        let outgoing_wire = serde_json::to_value(&outgoing).expect("serialize outgoing access pending");
        assert_ne!(incoming_wire, outgoing_wire);
        assert!(matches!(
            serde_json::from_value::<PendingRequestKind>(incoming_wire).expect("deserialize incoming access pending"),
            PendingRequestKind::AccessRequestIncoming { .. }
        ));
        assert!(matches!(
            serde_json::from_value::<PendingRequestKind>(outgoing_wire).expect("deserialize outgoing access pending"),
            PendingRequestKind::AccessRequestOutgoing { .. }
        ));
    }

    #[test]
    fn cancel_access_request_contract_serde_roundtrip_preserves_identity() {
        let request_id = uuid::Uuid::now_v7();
        let invoke = CancelAccessRequestInvoke {
            endpoint_id: "peer-a".to_string(),
            request_id,
        };
        let invoke_wire = serde_json::to_value(&invoke).expect("serialize cancel access invoke");
        assert_eq!(
            invoke_wire,
            serde_json::json!({
                "endpoint_id": "peer-a",
                "request_id": request_id,
            })
        );
        let invoke_roundtrip =
            serde_json::from_value::<CancelAccessRequestInvoke>(invoke_wire).expect("deserialize cancel access invoke");
        assert_eq!(invoke_roundtrip.endpoint_id, "peer-a");
        assert_eq!(invoke_roundtrip.request_id, request_id);

        let request = crate::structs::request::AccessRequestCancel { request_id };
        let request_wire = serde_json::to_value(&request).expect("serialize cancel access request");
        assert_eq!(request_wire, serde_json::json!({ "request_id": request_id }));
        let request_roundtrip = serde_json::from_value::<crate::structs::request::AccessRequestCancel>(request_wire)
            .expect("deserialize cancel access request");
        assert_eq!(request_roundtrip.request_id, request_id);
    }

    #[test]
    fn send_access_request_requires_role_and_relation() {
        let missing_role = serde_json::json!({
            "endpoint_id": "peer-a",
            "message": null,
            "requested_relation": "Friend"
        });
        let missing_relation = serde_json::json!({
            "endpoint_id": "peer-a",
            "message": null,
            "requested_role": "Library"
        });

        let role_err = serde_json::from_value::<SendAccessRequestInvoke>(missing_role).unwrap_err();
        let relation_err = serde_json::from_value::<SendAccessRequestInvoke>(missing_relation).unwrap_err();
        assert!(role_err.to_string().contains("requested_role"));
        assert!(relation_err.to_string().contains("requested_relation"));
    }

    #[test]
    fn send_access_request_return_serde_roundtrip_preserves_business_outcome() {
        for outcome in [
            SendAccessRequestReturn::Admitted,
            SendAccessRequestReturn::RateLimited,
            SendAccessRequestReturn::Busy,
            SendAccessRequestReturn::Conflict,
            SendAccessRequestReturn::Forbidden,
        ] {
            let wire = serde_json::to_value(outcome).expect("serialize access request outcome");
            assert_eq!(
                serde_json::from_value::<SendAccessRequestReturn>(wire).expect("deserialize access request outcome"),
                outcome
            );
        }
    }

    #[test]
    fn initiate_pairing_return_serde_roundtrip_preserves_business_outcome() {
        let session = PairingSessionRef {
            request_id: uuid::Uuid::now_v7(),
            pairing_session_id: uuid::Uuid::now_v7(),
        };
        for outcome in [
            InitiatePairingReturn::Started { session },
            InitiatePairingReturn::ConvergedAsResponder { session },
            InitiatePairingReturn::AlreadyBound,
            InitiatePairingReturn::RateLimited,
        ] {
            let wire = serde_json::to_value(&outcome).expect("serialize pairing outcome");
            assert_eq!(
                serde_json::from_value::<InitiatePairingReturn>(wire).expect("deserialize pairing outcome"),
                outcome
            );
        }
    }

    #[test]
    fn pairing_contract_collision_outcome_and_terminal_identity_roundtrip() {
        use crate::structs::{emit::PairingEndedMsg, request::PairingRequestConflict};

        let request_id = uuid::Uuid::now_v7();
        let pairing_session_id = uuid::Uuid::now_v7();
        let conflict = PairingRequestConflict::SimultaneousInitiationLost {
            winner_request_id: request_id,
            winner_pairing_session_id: pairing_session_id,
        };
        let conflict_wire = serde_json::to_value(&conflict).expect("serialize pairing conflict");
        assert_eq!(
            conflict_wire,
            serde_json::json!({
                "kind": "simultaneous_initiation_lost",
                "winner_request_id": request_id,
                "winner_pairing_session_id": pairing_session_id,
            })
        );
        assert_eq!(
            serde_json::from_value::<PairingRequestConflict>(conflict_wire).expect("deserialize pairing conflict"),
            conflict
        );

        let ended = PairingEndedMsg {
            endpoint_id: "peer-a".to_string(),
            request_id,
            pairing_session_id,
            reason: PairingEndReason::Timeout,
        };
        let ended_wire = serde_json::to_value(&ended).expect("serialize pairing terminal");
        let ended_roundtrip =
            serde_json::from_value::<PairingEndedMsg>(ended_wire).expect("deserialize pairing terminal");
        assert_eq!(ended_roundtrip.endpoint_id, "peer-a");
        assert_eq!(ended_roundtrip.request_id, request_id);
        assert_eq!(ended_roundtrip.pairing_session_id, pairing_session_id);
        assert!(matches!(ended_roundtrip.reason, PairingEndReason::Timeout));
    }

    #[test]
    fn approve_access_request_requires_role_and_relation() {
        let missing_role = serde_json::json!({
            "request_id": uuid::Uuid::now_v7(),
            "custom_permissions": null,
            "user_relation": "Friend"
        });
        let missing_relation = serde_json::json!({
            "request_id": uuid::Uuid::now_v7(),
            "custom_permissions": null,
            "device_role": "Player"
        });

        let role_err = serde_json::from_value::<ApproveAccessRequestInvoke>(missing_role).unwrap_err();
        let relation_err = serde_json::from_value::<ApproveAccessRequestInvoke>(missing_relation).unwrap_err();
        assert!(role_err.to_string().contains("device_role"));
        assert!(relation_err.to_string().contains("user_relation"));
    }

    #[test]
    fn pending_access_request_kind_requires_role_and_relation() {
        for kind in ["AccessRequestIncoming", "AccessRequestOutgoing"] {
            let missing_role = serde_json::json!({
                (kind): {
                    "requested_relation": "Friend"
                }
            });
            let missing_relation = serde_json::json!({
                (kind): {
                    "requested_role": "Library"
                }
            });

            let role_err = serde_json::from_value::<PendingRequestKind>(missing_role).unwrap_err();
            let relation_err = serde_json::from_value::<PendingRequestKind>(missing_relation).unwrap_err();
            assert!(role_err.to_string().contains("requested_role"));
            assert!(relation_err.to_string().contains("requested_relation"));
        }
    }
}

/// The ordinary access request has already ended at the granting client.
#[derive(Debug, thiserror::Error)]
#[error("request not found or expired")]
pub struct AccessRequestNotPending;
