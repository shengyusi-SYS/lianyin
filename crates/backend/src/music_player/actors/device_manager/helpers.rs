use super::*;
use lianyin_share::structs::identity::RuntimeCleanupRemoteDeviceCursor;
use lianyin_share::structs::player_state::RemoteZoneDeviceRelation;

/// 远程设备 ID 前缀
pub(crate) const REMOTE_DEVICE_PREFIX: &str = "remote:";

/// 生成远程设备的全局唯一 ID
pub(crate) fn make_remote_device_id(endpoint_id: &EndpointId, device_id: &str) -> String {
    format!("{}{}:{}", REMOTE_DEVICE_PREFIX, endpoint_id, device_id)
}

/// 解析远程设备 ID，返回 (endpoint_id, remote_device_id)
pub(crate) fn parse_remote_device_id(device_id: &str) -> Option<(&str, &str)> {
    let stripped = device_id.strip_prefix(REMOTE_DEVICE_PREFIX)?;
    let (endpoint_id, remote_device_id) = stripped.split_once(':')?;
    Some((endpoint_id, remote_device_id))
}

pub(crate) fn build_remote_device_info(
    global_device_id: &str,
    entry: &RemoteDeviceEntry,
) -> lianyin_share::structs::player_state::AudioDeviceInfoSerializable {
    let mut info = entry.info.clone();
    info.id = global_device_id.to_string();
    info.endpoint_id = Some(entry.endpoint_id);
    info.client_name = Some(entry.client_name.clone());
    info
}

/// 远程设备缓存条目
pub(crate) struct RemoteDeviceEntry {
    /// 设备信息（用于前端展示）
    pub(crate) info: lianyin_share::structs::player_state::AudioDeviceInfoSerializable,
    /// 远端节点 ID
    pub(crate) endpoint_id: EndpointId,
    /// 远端客户端名称
    pub(crate) client_name: String,
}

#[derive(Clone, Debug)]
pub(crate) struct EstablishedRemoteDeviceSession {
    pub(crate) endpoint_id: EndpointId,
    pub(crate) device_instance_id: String,
    pub(crate) share_revision: u64,
    pub(crate) session_id: String,
    pub(crate) release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
}

impl PartialEq for EstablishedRemoteDeviceSession {
    fn eq(&self, other: &Self) -> bool {
        self.endpoint_id == other.endpoint_id
            && self.device_instance_id == other.device_instance_id
            && self.share_revision == other.share_revision
            && self.session_id == other.session_id
    }
}

impl Eq for EstablishedRemoteDeviceSession {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteRelationPhase {
    Inactive,
    AwaitingResume {
        request_generation: u64,
        wake_revision: u64,
    },
    AwaitingAttach {
        attach_token: uuid::Uuid,
    },
    Active,
    AwaitingSessionRelease,
    TerminalDeletePending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalRemoteRelationCleanupProgress {
    ZoneRemoval,
    ClockRemoval,
    Persistence,
}

pub(super) enum RemoteRelationWait {
    DefaultPreparation(tokio_util::sync::CancellationToken),
    Ready {
        readiness: RemoteRelationReadiness,
        attach_token: Option<uuid::Uuid>,
        wait_for_recovery: bool,
    },
    OutputRouteResume {
        resume: crate::music_player::types::RemoteRouteResume,
        in_flight: Option<(ractor::ActorId, ProxyIncarnation)>,
    },
}

pub(super) struct RemoteRelationWaiter {
    pub(super) kind: RemoteRelationWait,
    pub(super) reply: ractor::RpcReplyPort<bool>,
}

impl RemoteRelationWaiter {
    pub(super) fn retain_for_session_handoff(&mut self) -> bool {
        if self.reply.is_closed() {
            return false;
        }
        match &mut self.kind {
            RemoteRelationWait::Ready {
                attach_token,
                wait_for_recovery,
                ..
            } => {
                *attach_token = None;
                *wait_for_recovery
            }
            RemoteRelationWait::OutputRouteResume { resume, .. } => !resume.cancellation.is_cancelled(),
            RemoteRelationWait::DefaultPreparation(cancellation) => !cancellation.is_cancelled(),
        }
    }
}

pub(crate) struct RemoteRelationConvergence {
    pub(crate) zone_id: ZoneId,
    pub(crate) relation: RemoteZoneDeviceRelation,
    pub(super) recovery: RecoveryMachine,
    pub(super) readiness_waiters: Vec<RemoteRelationWaiter>,
    pub(crate) next_request_generation: u64,
    pub(super) upgrade_notice_generation: Option<crate::music_player::types::EndpointRecoveryGeneration>,
}

impl RemoteRelationConvergence {
    pub(crate) fn phase(&self) -> RemoteRelationPhase {
        self.recovery.phase()
    }
}

#[derive(Clone)]
pub(crate) struct RemoteProxyEntry {
    pub(crate) actor: ActorRef<LocalDeviceMessage>,
    pub(crate) incarnation: ProxyIncarnation,
    pub(crate) control_revision: ControlEligibilityRevision,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RemoteSnapshotCursor {
    pub(crate) owner_epoch: u64,
    pub(crate) sequence: u64,
}

pub(crate) fn should_apply_remote_snapshot(
    last_cursor: Option<RemoteSnapshotCursor>,
    owner_epoch: u64,
    sequence: u64,
) -> bool {
    let Some(last_cursor) = last_cursor else {
        return true;
    };
    owner_epoch > last_cursor.owner_epoch || (owner_epoch == last_cursor.owner_epoch && sequence > last_cursor.sequence)
}

pub(crate) fn should_skip_runtime_cleanup_remote_device_removal(
    current_cursor: Option<RemoteSnapshotCursor>,
    observed_cursor: Option<RuntimeCleanupRemoteDeviceCursor>,
) -> bool {
    current_cursor.is_some_and(|current| {
        let current = RuntimeCleanupRemoteDeviceCursor {
            owner_epoch: current.owner_epoch,
            sequence: current.sequence,
        };
        observed_cursor
            .map(|observed| current.is_newer_than(observed))
            .unwrap_or(true)
    })
}
