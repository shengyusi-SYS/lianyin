use serde::{Deserialize, Serialize};

use super::CollectionPage;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputCommand {
    List(CollectionPage),
    Pending(CollectionPage),
    Usage { device_id: String },
    JoinPolicy { device_id: String },
    SetJoinPolicy { device_id: String, enabled: bool },
    SetEnabled { device_id: String, enabled: bool },
    Rename { device_id: String, name: Option<String> },
    SetDelay { device_id: String, milliseconds: f32 },
    SetAutoApprove { enabled: bool },
    SetAutoRestore { device_id: String, enabled: bool },
    Claim { device_id: String },
    Release { device_id: String },
    Respond { request_id: String, approve: bool },
    CancelClaim { endpoint_id: String, request_id: String },
    ForceRelease { device_id: String },
    RevokeSharing { device_id: String },
}
