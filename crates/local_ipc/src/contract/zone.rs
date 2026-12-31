use lianyin_share::{
    EndpointId,
    structs::{
        player_state::ZoneTransportPreference,
        zone_control::{ZoneCapabilities, ZoneTarget},
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::CollectionPage;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneCommand {
    List(CollectionPage),
    Create {
        name: String,
        device_ids: Vec<String>,
    },
    Rename {
        zone: String,
        name: String,
    },
    Delete {
        zone: String,
    },
    Select {
        zone: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Directory {
        host: Option<EndpointId>,
        page: CollectionPage,
    },
    Joined(CollectionPage),
    Details {
        target: ZoneTarget,
    },
    Join {
        target: ZoneTarget,
    },
    Invite {
        #[serde(default)]
        retry_request_id: Option<Uuid>,
        target: ZoneTarget,
        client_endpoint_id: EndpointId,
        initial_capabilities: ZoneCapabilities,
    },
    PeerPolicy {
        peer: EndpointId,
    },
    SetPeerPolicy {
        peer: EndpointId,
        policy: lianyin_share::structs::zone_control::ZonePeerPolicy,
    },
    JoinStatus {
        target: ZoneTarget,
        request_id: Uuid,
    },
    RespondJoin {
        #[serde(default)]
        initial_capabilities: ZoneCapabilities,
        target: ZoneTarget,
        request_id: Uuid,
        accept: bool,
    },
    CancelJoin {
        target: ZoneTarget,
        request_id: Uuid,
    },
    Pending(CollectionPage),
    Capabilities {
        target: ZoneTarget,
        client_endpoint_id: EndpointId,
        membership_id: Uuid,
        capabilities: ZoneCapabilities,
    },
    RemoveMember {
        target: ZoneTarget,
        client_endpoint_id: EndpointId,
        membership_id: Uuid,
    },
    Leave {
        target: ZoneTarget,
        membership_id: Uuid,
    },
    AddOutput {
        zone: String,
        device_id: String,
        #[serde(default)]
        allow_provider_view: bool,
    },
    RemoveOutput {
        zone: String,
        device_id: String,
    },
    SetSource {
        zone: String,
        preference: lianyin_share::structs::player_state::ZoneSourcePreference,
    },
    SetChannels {
        zone: String,
        changes: lianyin_share::structs::player_state::ZoneChannelChanges,
    },
    SetTransport {
        zone: String,
        preference: ZoneTransportPreference,
    },
    SetMixing {
        zone: String,
        background_percent: Option<u8>,
        latency_limit: Option<lianyin_share::structs::audio_input::ZoneLatencyLimit>,
    },
}
