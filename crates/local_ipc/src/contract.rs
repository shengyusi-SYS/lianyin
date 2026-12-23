use lianyin_share::structs::bootstrap::SetupPermissionKind;
use lianyin_share::structs::catalog_metadata::{
    CatalogUpdateCounts, CatalogUpdateFailedScope, CatalogUpdateFailure, CatalogUpdatePhase, CatalogUpdateSource,
    CatalogUpdateTarget, CatalogUpdateView,
};
use lianyin_share::structs::commercial_authorization::CommercialPageKind;
use lianyin_share::structs::external_source::{
    ExternalLibraryScope, ExternalSourceConnection, UpdateExternalSourceAuthInvoke,
};
use lianyin_share::structs::invoke::LibraryCursor;
use lianyin_share::structs::query::MusicCursor;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// Version 1 hosts ignore Select.host and could select a same-ID local Zone.
// The existing envelope check rejects mixed versions before any business Invoke.
pub const CLI_SCHEMA_VERSION: u32 = 2;

mod music;
pub use music::{MusicCommand, PlaylistCommand};
mod output;
mod playback;
mod queue;
mod zone;
pub use output::OutputCommand;
pub use playback::{CollectionTrack, PlaybackCommand, PlaybackSource};
pub use queue::QueueCommand;
pub use zone::ZoneCommand;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CliRequest {
    pub schema_version: u32,
    pub profile_hash: String,
    pub request_id: String,
    pub command: CliCommand,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliCommand {
    Playback(PlaybackCommand),
    Queue(QueueCommand),
    Output(OutputCommand),
    Zone(ZoneCommand),
    Service(ServiceCommand),
    Setup(SetupCommand),
    Settings(SettingsCommand),
    Network(NetworkCommand),
    Storage(StorageCommand),
    Source(SourceCommand),
    Resource(ResourceCommand),
    Library(LibraryCommand),
    Music(MusicCommand),
    Playlist(PlaylistCommand),
    Subscription(SubscriptionCommand),
    Update(UpdateCommand),
    Node(NodeCommand),
    Pair(PairCommand),
    Access(AccessCommand),
    Commercial(CommercialCommand),
}

impl CliCommand {
    pub fn is_mutation(&self) -> bool {
        match self {
            Self::Settings(SettingsCommand::Capture {
                enabled: None,
                zone: None,
            }) => false,
            Self::Playback(
                PlaybackCommand::Status { .. }
                | PlaybackCommand::Inputs { .. }
                | PlaybackCommand::Input { .. }
                | PlaybackCommand::Collections(_)
                | PlaybackCommand::CollectionTracks { .. },
            )
            | Self::Queue(QueueCommand::List { .. } | QueueCommand::Tracks { .. })
            | Self::Output(
                OutputCommand::List(_)
                | OutputCommand::Pending(_)
                | OutputCommand::Usage { .. }
                | OutputCommand::JoinPolicy { .. },
            )
            | Self::Zone(
                ZoneCommand::List(_)
                | ZoneCommand::Directory { .. }
                | ZoneCommand::Joined(_)
                | ZoneCommand::Details { .. }
                | ZoneCommand::PeerPolicy { .. }
                | ZoneCommand::JoinStatus { .. }
                | ZoneCommand::Pending(_),
            )
            | Self::Service(ServiceCommand::Status | ServiceCommand::LogLevel { level: None })
            | Self::Setup(SetupCommand::Status)
            | Self::Network(NetworkCommand::Status)
            | Self::Storage(StorageCommand::Status)
            | Self::Settings(SettingsCommand::Status)
            | Self::Resource(ResourceCommand::List { .. })
            | Self::Source(SourceCommand::List(_) | SourceCommand::Check { .. } | SourceCommand::Browse { .. })
            | Self::Library(
                LibraryCommand::List { .. }
                | LibraryCommand::ScanStatus { .. }
                | LibraryCommand::Search { .. }
                | LibraryCommand::Tracks { .. },
            )
            | Self::Music(MusicCommand::Detail { .. } | MusicCommand::Lyrics { .. } | MusicCommand::Liked { .. })
            | Self::Playlist(PlaylistCommand::Details { .. } | PlaylistCommand::Remote { .. })
            | Self::Subscription(SubscriptionCommand::Browse { .. })
            | Self::Update(UpdateCommand::Status { .. } | UpdateCommand::Diff { .. })
            | Self::Node(
                NodeCommand::Addresses | NodeCommand::Identity | NodeCommand::List(_) | NodeCommand::Discover(_),
            )
            | Self::Pair(PairCommand::Status { .. })
            | Self::Access(AccessCommand::Pending(_))
            | Self::Commercial(
                CommercialCommand::Status
                | CommercialCommand::Verify
                | CommercialCommand::PageUrl { .. }
                | CommercialCommand::ActivationStatus,
            ) => false,
            Self::Playback(_)
            | Self::Queue(_)
            | Self::Output(_)
            | Self::Zone(_)
            | Self::Service(
                ServiceCommand::Stop | ServiceCommand::Retry { .. } | ServiceCommand::LogLevel { level: Some(_) },
            )
            | Self::Setup(_)
            | Self::Network(_)
            | Self::Storage(_)
            | Self::Settings(_)
            | Self::Resource(_)
            | Self::Source(_)
            | Self::Library(_)
            | Self::Music(_)
            | Self::Playlist(_)
            | Self::Subscription(_)
            | Self::Update(_)
            | Self::Node(_)
            | Self::Pair(_)
            | Self::Access(_)
            | Self::Commercial(_) => true,
        }
    }
}

pub use lianyin_share::structs::settings::ListenPort;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceCommand {
    Status,
    Stop,
    Retry { port: Option<ListenPort> },
    LogLevel { level: Option<lianyin_logging::LogLevel> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupCommand {
    Status,
    SetPermission { kind: SetupPermissionKind, allowed: bool },
    SetName { name: String },
    SetSharing { enabled: bool },
    Complete { accepted_license_version: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsCommand {
    Status,
    Capture {
        enabled: Option<bool>,
        zone: Option<String>,
    },
    SetName {
        name: String,
    },
    SetSharing {
        enabled: bool,
    },
    SetUpdatePolicy {
        policy: lianyin_share::structs::settings::CatalogUpdatePolicy,
    },
    SetFileBehavior {
        behavior: lianyin_share::structs::audio_input::FilePlaybackBehavior,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceCommand {
    List(CollectionPage),
    Check {
        connection: ExternalSourceConnection,
    },
    Add {
        name: String,
        connection: ExternalSourceConnection,
    },
    Browse {
        source_id: String,
        path: Option<String>,
        #[serde(flatten)]
        page: CollectionPage,
    },
    UpdateAuth(UpdateExternalSourceAuthInvoke),
    Remove {
        source_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceCommand {
    List {
        from: Option<lianyin_share::EndpointId>,
    },
    Add {
        name: String,
        location: lianyin_share::structs::audio_input::AudioSourceLocation,
        zone: Option<String>,
    },
    Share {
        resource: String,
        published: bool,
    },
    Remove {
        resource: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryListScope {
    Any,
    Root,
    Parent { parent_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryCommand {
    List {
        ids: Vec<String>,
        scope: LibraryListScope,
        #[serde(default)]
        cursor: Option<LibraryCursor>,
        #[serde(default = "default_page_limit")]
        limit: u32,
    },
    Add {
        path: String,
        #[serde(default)]
        network_mount: bool,
    },
    AddExternal {
        name: String,
        source_id: String,
        scope: ExternalLibraryScope,
        auto_update: bool,
    },
    SetScanPolicy {
        library_id: String,
        retention: Option<String>,
        network_mount: Option<bool>,
        basic_mode: Option<bool>,
        auto_watch: Option<bool>,
    },
    SetAutoUpdate {
        library_id: String,
        enabled: bool,
    },
    SetShared {
        library_id: String,
        enabled: bool,
    },
    Remove {
        library_id: String,
    },
    Scan {
        library_id: String,
    },
    ScanAll,
    ScanStop {
        library_id: String,
        activity_id: String,
    },
    ScanStatus {
        #[serde(default)]
        library_id: Option<String>,
        #[serde(default)]
        cursor: Option<LibraryCursor>,
        #[serde(default = "default_page_limit")]
        limit: u32,
    },
    Tracks {
        library_id: Option<String>,
        cursor: Option<MusicCursor>,
        limit: u32,
    },
    Search {
        library_id: Option<String>,
        keyword: String,
        offset: u32,
        limit: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionCommand {
    Browse {
        endpoint_id: Option<String>,
        parent_id: Option<String>,
        #[serde(flatten)]
        page: CollectionPage,
    },
    Add {
        endpoint_id: String,
        library_id: String,
    },
    Remove {
        library_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateCommand {
    Start {
        target: lianyin_share::structs::catalog_metadata::CatalogUpdateTarget,
    },
    Status {
        target: lianyin_share::structs::catalog_metadata::CatalogUpdateTarget,
    },
    Diff {
        target: lianyin_share::structs::catalog_metadata::CatalogUpdateTarget,
        #[serde(default)]
        cursor: Option<UpdateDiffCursor>,
        #[serde(default = "default_page_limit")]
        limit: u32,
    },
    Decide {
        operation_id: String,
        view_revision: u64,
        choice: UpdateChoice,
    },
    Stop {
        operation_id: String,
    },
    Retry {
        operation_id: String,
    },
}

fn default_page_limit() -> u32 {
    50
}

/// A continuation over an existing collection ordered by its unique IDs.
/// Callers retain the original source/path; this does not create a snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionPage {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_page_limit")]
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateDiffCursor {
    pub operation_id: String,
    pub revision: u64,
    pub offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChoice {
    AcceptSource,
    KeepLocal,
}

/// The existing operation's short CLI projection. No independent lifecycle state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogUpdateSummary {
    pub operation_id: String,
    pub request_id: String,
    pub target: CatalogUpdateTarget,
    pub display_name: String,
    pub source: CatalogUpdateSource,
    pub revision: u64,
    pub phase: CatalogUpdatePhase,
    pub counts: CatalogUpdateCounts,
    pub enumeration_complete: bool,
    pub failure: Option<CatalogUpdateFailure>,
    pub differences_count: usize,
    pub failed_scopes: Vec<CatalogUpdateFailedScope>,
}

impl CatalogUpdateSummary {
    pub fn is_partial(&self) -> bool {
        self.counts.failed > 0 || !self.enumeration_complete || self.failure.is_some()
    }
}

impl From<&CatalogUpdateView> for CatalogUpdateSummary {
    fn from(view: &CatalogUpdateView) -> Self {
        Self {
            operation_id: view.operation_id.clone(),
            request_id: view.request_id.clone(),
            target: view.target.clone(),
            display_name: view.display_name.clone(),
            source: view.source.clone(),
            revision: view.revision,
            phase: view.phase,
            counts: view.counts.clone(),
            enumeration_complete: view.enumeration_complete,
            failure: view.failure,
            differences_count: view.differences.len(),
            failed_scopes: view.failed_scopes.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkCommand {
    Status,
    Set(lianyin_share::structs::invoke::SetNetworkPreferencesInvoke),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageCommand {
    Status,
    ClearAudio,
    ClearCovers,
    Set {
        automatic_fetch: Option<bool>,
        retain_covers: Option<bool>,
    },
    Retention {
        retention: lianyin_share::structs::settings::AudioRetention,
    },
    Solidify {
        enabled: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeCommand {
    Addresses,
    Probe {
        endpoint_id: String,
    },
    Nickname {
        endpoint_id: String,
        name: String,
    },
    Block {
        endpoint_id: String,
    },
    Unblock {
        endpoint_id: String,
    },
    RemoveAddress {
        endpoint_id: String,
        host: String,
        port: std::num::NonZeroU16,
    },
    Identity,
    Discover(CollectionPage),
    List(CollectionPage),
    Connect {
        address: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairCommand {
    Start {
        endpoint_id: String,
    },
    Confirm {
        endpoint_id: String,
        request_id: String,
        session_id: String,
    },
    Continue {
        endpoint_id: String,
        request_id: String,
        session_id: String,
    },
    Status {
        endpoint_id: String,
        request_id: String,
        session_id: String,
    },
    Cancel {
        endpoint_id: String,
        request_id: String,
        session_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessCommand {
    Cancel {
        endpoint_id: String,
        request_id: String,
    },
    Relinquish {
        endpoint_id: String,
    },
    Update {
        endpoint_id: String,
        role: String,
        relation: String,
        permissions_bits: Option<u64>,
    },
    Pending(CollectionPage),
    Request {
        endpoint_id: String,
        role: String,
        relation: String,
        message: Option<String>,
    },
    Approve {
        request_id: String,
        role: String,
        relation: String,
        permissions_bits: Option<u64>,
    },
    Reject {
        request_id: String,
    },
    Revoke {
        endpoint_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialCommand {
    Status,
    LoginStart,
    LoginPoll { attempt_id: String },
    LoginCancel { attempt_id: String },
    Verify,
    ActivateDevice,
    StartTrial,
    PageUrl { page: CommercialPageKind },
    ActivationStart { endpoint_id: String },
    ActivationStatus,
    ActivationCancel { operation_id: String },
    Logout,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CliResponse {
    pub schema_version: u32,
    pub request_id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<CliError>,
}

impl CliResponse {
    pub fn success(request_id: impl Into<String>, data: Value) -> Self {
        Self {
            schema_version: CLI_SCHEMA_VERSION,
            request_id: request_id.into(),
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn failure(request_id: impl Into<String>, error: CliError) -> Self {
        Self {
            schema_version: CLI_SCHEMA_VERSION,
            request_id: request_id.into(),
            ok: false,
            data: None,
            error: Some(error),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliError {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sharing: Option<lianyin_share::structs::zone_control::ZoneSourceSharingHint>,
    pub code: CliErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<CliErrorDetails>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CliErrorDetails {
    ZoneQueueEdit {
        queue: lianyin_share::structs::zone_control::ZoneQueueRef,
        operation_id: Option<lianyin_share::structs::zone_control::ZoneEditOperationId>,
        failure: lianyin_share::structs::zone_control::ZoneEditInputFailure,
    },
    ZoneWorkspaceEdit {
        target: lianyin_share::structs::zone_control::ZoneTarget,
        operation_id: Option<lianyin_share::structs::zone_control::ZoneEditOperationId>,
        failure: lianyin_share::structs::zone_control::ZoneEditInputFailure,
    },
    ZoneAccess {
        target: Option<lianyin_share::structs::zone_control::ZoneTarget>,
        failure: lianyin_share::structs::zone_control::ZoneAccessError,
    },
    ZoneCommand {
        target: lianyin_share::structs::zone_control::ZoneTarget,
        operation_id: Option<lianyin_share::structs::zone_control::ZoneOperationId>,
        failure: lianyin_share::structs::zone_control::ZoneInputFailure,
    },
    RegionNotFound {
        selector: String,
    },
    AmbiguousRegion {
        candidates: Vec<CliRegionCandidate>,
    },
    OutputNotFound {
        device_id: String,
    },
    OutputNotInRegion {
        zone_id: String,
        device_id: String,
    },
    LoginDenied,
    LoginExpired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliRegionCandidate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<lianyin_share::structs::zone_control::ZoneTarget>,
    pub id: String,
    pub name: String,
}

impl CliError {
    pub fn new(code: CliErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
            source_sharing: None,
        }
    }

    pub fn with_details(mut self, details: CliErrorDetails) -> Self {
        self.details = Some(details);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliErrorCode {
    Cancelled,
    InvalidArgument,
    Unavailable,
    Indeterminate,
    ResponseTooLarge,
    BackendError,
    Internal,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{AccessCommand, CliCommand, CliError, CliErrorCode, CliRequest, CliResponse};

    #[test]
    fn cli_request_round_trips_without_losing_command_fields() {
        let request = CliRequest {
            schema_version: 2,
            profile_hash: "profile-a".to_string(),
            request_id: "018f47c2-4ee7-7c7a-95d2-d10a326f6e43".to_string(),
            command: CliCommand::Access(AccessCommand::Approve {
                request_id: "018f47c2-4ee7-7c7a-95d2-d10a326f6e44".to_string(),
                role: "library".to_string(),
                relation: "friend".to_string(),
                permissions_bits: Some(5),
            }),
        };

        let encoded = serde_json::to_vec(&request).expect("serialize CLI request");
        let decoded: CliRequest = serde_json::from_slice(&encoded).expect("deserialize CLI request");

        assert_eq!(decoded, request);
    }

    #[test]
    fn cli_response_serializes_exact_success_envelope() {
        let response = CliResponse::success(
            "018f47c2-4ee7-7c7a-95d2-d10a326f6e43",
            json!({ "running": true, "protocol_version": 1 }),
        );

        assert_eq!(
            serde_json::to_value(response).expect("serialize success response"),
            json!({
                "schema_version": 2,
                "request_id": "018f47c2-4ee7-7c7a-95d2-d10a326f6e43",
                "ok": true,
                "data": { "running": true, "protocol_version": 1 }
            })
        );
    }

    #[test]
    fn cli_response_serializes_exact_error_envelope() {
        let response = CliResponse::failure(
            "018f47c2-4ee7-7c7a-95d2-d10a326f6e43",
            CliError::new(CliErrorCode::Unavailable, "backend unavailable"),
        );

        assert_eq!(
            serde_json::to_value(response).expect("serialize error response"),
            json!({
                "schema_version": 2,
                "request_id": "018f47c2-4ee7-7c7a-95d2-d10a326f6e43",
                "ok": false,
                "error": {
                    "code": "unavailable",
                    "message": "backend unavailable"
                }
            })
        );
    }
}
