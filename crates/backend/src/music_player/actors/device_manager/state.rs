use super::*;
use crate::device_access::DeviceAccessCoordinator;
use crate::music_player::types::{
    CommittedLocalDeviceSnapshot, ControlEligibilityRevision, DeviceRuntimeCleanupRetrySender,
    EndpointRecoveryGeneration, RemotePermissionAuthorityStamp, RemoteReleaseFailureCategory, RendererOutputScope,
    RuntimeAdmissionState,
};

const REMOTE_RELEASE_FAILURE_CAP: usize = 256;
const REMOTE_RELEASE_FAILURE_MAX_ATTEMPTS: u32 = 5;
const REMOTE_RELEASE_FAILURE_RETRY_DELAY_MS: u64 = 30_000;
const REMOTE_RELATION_MUTATION_LEASE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Clone)]
pub(super) struct RemoteProxyReleaseFailure {
    pub(super) actor_id: ractor::ActorId,
    pub(super) release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
    pub(super) output_reservation: Option<PreciseOutputReservation>,
    pub(super) status: Option<u16>,
    pub(super) category: RemoteReleaseFailureCategory,
    pub(super) message: String,
    pub(super) attempts: u32,
    pub(super) updated_at_ms: u64,
    pub(super) next_retry_after_ms: Option<u64>,
    pub(super) retryable: bool,
    pub(super) in_flight: bool,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct RemoteSessionReleaseKey {
    pub(super) device_id: DeviceId,
    pub(super) proxy_incarnation: ProxyIncarnation,
    pub(super) session_id: String,
}

pub(super) struct RemoteSessionReleaseRetry {
    pub(super) device_id: DeviceId,
    pub(super) proxy_incarnation: ProxyIncarnation,
    pub(super) session_id: String,
    pub(super) release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
}

#[derive(Clone)]
pub(super) struct PendingPreciseAttach {
    pub(super) device: ActorRef<LocalDeviceMessage>,
    pub(super) attempt: PendingPreciseAttachAttempt,
    pub(super) reservation: PreciseOutputReservation,
}

#[cfg(feature = "sync-kernel")]
pub(super) struct WithheldOutputRouteReady {
    pub(super) zone_id: ZoneId,
    pub(super) zone_lifetime_id: crate::music_player::types::ZoneLifetimeId,
    pub(super) device_id: DeviceId,
    pub(super) recovery_token: crate::music_player::types::OutputRouteRecoveryToken,
    pub(super) covered_failure_epochs: HashSet<crate::music_player::types::ZoneDeliveryEpoch>,
}

#[cfg(feature = "sync-kernel")]
#[derive(Default)]
pub(super) struct OutputRouteFailureDeliveryOutbox {
    /// Immutable delivery facts derived from route-owner commits. This
    /// outbox survives route generation and actor replacement, but never
    /// decides fatal currentness or recovery.
    pub(super) pending_deliveries: Vec<crate::music_player::types::PendingZoneOutputRouteDelivery>,
    /// Fatal deliveries already consumed by the Zone but not yet covered by
    /// an acknowledged current Ready edge. These are recovery fences only.
    pub(super) acknowledged_fatal_fences: Vec<crate::music_player::types::PendingZoneOutputRouteDelivery>,
    /// Ready edges withheld per exact Zone lifetime until every covered fatal
    /// delivery has an end-to-end acknowledgement.
    pub(super) withheld_ready: Vec<WithheldOutputRouteReady>,
    /// Ready epochs whose immutable token was validated in the DeviceManager
    /// mailbox. Bounded by `pending_deliveries`.
    pub(super) granted_ready_epochs: HashSet<crate::music_player::types::ZoneDeliveryEpoch>,
    /// Exact deleted lifetimes retained only until all route/outbox references
    /// are quiescent and ZoneManager completes the retirement handshake.
    pub(super) retiring_zone_lifetimes: HashMap<
        crate::music_player::types::ZoneLifetimeId,
        crate::music_player::types::ZoneOutputRouteDeliveryTermination,
    >,
}

/// DeviceManager 状态
pub struct DeviceManagerState {
    pub(super) file_feeds: super::super::local_device::FileFeedExecutor,
    /// Native session interruption spans stream and actor replacement. Newer
    /// observations fence late activation results; None means no platform restriction.
    pub(super) local_audio_session: Option<lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke>,
    pub(super) default_activation: Option<super::SharedDefaultActivation>,
    #[cfg(test)]
    pub(super) test_default_activation: Option<super::TestDefaultActivation>,
    /// Output facts survive LocalDevice/session replacement.
    pub(super) output_route_policies: HashMap<DeviceId, super::SharedOutputRoutePolicy>,
    /// 最近一次本地枚举是否成功完成。成功的空枚举同样为 ready。
    pub(super) enumeration_ready: bool,
    /// 持久 share-intent 基线是否已经完整恢复并由 controller ack。
    pub(super) share_intent_ready: bool,
    /// 可供 Handler 做 per-caller projection 的原子基础快照。
    pub(super) committed_local_snapshot: Option<CommittedLocalDeviceSnapshot>,
    /// 首次 ready 发生在 Handler 注入前时保留一次发布请求。
    pub(super) ready_notification_pending: bool,
    /// 设备 ID 到运行时信息的映射（物理设备）
    pub(super) devices: HashMap<DeviceId, DeviceRuntimeInfo>,
    /// 已撤出 projection/admission、仍等待 actor join 证明的物理设备。
    pub(super) pending_physical_terminations: HashMap<DeviceId, PendingPhysicalTermination>,
    /// CPAL 系统默认输出入口的 ID；Android 为逻辑 `aaudio:-1`，不是物理映射。
    pub(super) default_device_id: Option<DeviceId>,
    /// 由 DeviceManager 显式取得并持有的 CPAL 系统默认输出 handle。
    pub(super) default_cpal_device: Option<cpal::Device>,
    /// 逻辑默认输出的 route/lease owner。
    #[cfg(feature = "sync-kernel")]
    pub(super) default_output_route: Option<super::super::local_device::output_slot::SharedOutputRoute>,
    /// 正在重建的旧 default generation；跨 stop/join timeout 保留，避免 retry 重复推进。
    #[cfg(feature = "sync-kernel")]
    pub(super) default_rebuild_generation: Option<super::super::local_device::renderer_binding::RouteGeneration>,
    /// Derived delivery outbox for exact route-fatal facts and Ready edges
    /// withheld behind them. Route owners remain the sole fatal/currentness
    /// and recovery authority.
    #[cfg(feature = "sync-kernel")]
    pub(super) output_route_failure_delivery_outbox: OutputRouteFailureDeliveryOutbox,
    /// 默认输出对 consumer 的运行时准入状态。
    pub(super) default_route_admission: DefaultRouteAdmission,
    pub(super) default_replacement_replies: Vec<(ZoneId, ractor::RpcReplyPort<Option<ActorRef<LocalDeviceMessage>>>)>,
    /// cpal Host 引用
    pub(super) host: cpal::Host,
    /// EmitSender 引用（用于通知前端设备变化）
    pub(super) emit_sender: Option<Arc<dyn lianyin_share::structs::emit::EmitSenderTrait>>,
    /// "默认设备"对应的 LocalDevice Actor
    /// 独立于物理设备的 local_device，因为默认设备可能切换到不同物理设备
    pub(super) default_local_device: Option<ActorRef<LocalDeviceMessage>>,
    /// "默认设备"Actor 的 JoinHandle，用于等待 Actor 完全停止
    pub(super) default_local_device_handle: Option<LocalDeviceJoin>,
    /// 当前默认 LocalDevice actor 最近一次实际取得的 lease generation 见证。
    #[cfg(feature = "sync-kernel")]
    pub(super) default_local_device_route_generation:
        Option<super::super::local_device::renderer_binding::SharedRouteGeneration>,
    /// Android 对外 `__default__` 投影实例代次
    pub(super) default_projection_instance_id: Option<String>,
    /// 逻辑默认设备的占用态
    pub(super) default_occupancy: DeviceOccupancy,
    /// Android `__default__` 的兼容单值投影。
    ///
    /// 只由 `device_users` 中唯一的 Zone user 派生，多个 Zone 共存时为
    /// `None`；不得用于 admission、迁移或 output owner 裁决。
    pub(super) default_route_holder_zone_id: Option<ZoneId>,
    /// 设备使用追踪：记录每个设备被哪些 user 使用（Zone 或远端 session）
    pub(super) device_users: HashMap<DeviceId, HashSet<DeviceUser>>,
    /// Exact Precise execution handles used for attach ambiguity and cleanup.
    /// Canonical output admission/currentness belongs exclusively to
    /// `OutputRouteOwner`; this map never rejects a peer scope on the same route.
    pub(super) precise_output_reservations: HashMap<RendererOutputScope, PreciseOutputReservation>,
    /// DeviceManager is the sole cleanup owner while renderer Attach completion is ambiguous.
    pub(super) pending_precise_attaches: HashMap<(SessionId, StreamExecutionTuple), PendingPreciseAttach>,
    /// ZoneManager 引用（用于设备变更时通知 Zone）
    pub(super) zone_manager: Option<ActorRef<ZoneManagerMessage>>,
    /// 远程设备缓存：global_device_id → RemoteDeviceEntry
    pub(super) remote_devices: HashMap<DeviceId, RemoteDeviceEntry>,
    /// 每个远端节点最后一次应用的快照游标 `(owner_epoch, sequence)`
    pub(super) remote_snapshot_cursors: HashMap<EndpointId, RemoteSnapshotCursor>,
    /// A session reply observes one device and cannot consume a roster version.
    pub(super) prepared_default_output_cursors: HashMap<EndpointId, RemoteSnapshotCursor>,
    /// 每个远端节点当前已接受的唯一恢复代次。
    pub(super) remote_recovery_generations: HashMap<EndpointId, EndpointRecoveryGeneration>,
    /// 每个 endpoint 的 `HW_ENUMERATE` 运行期资格投影。
    pub(super) remote_enumerate_eligibility: HashMap<EndpointId, bool>,
    /// 每个 endpoint 的 control gate 与 authority revision。
    pub(super) remote_control_eligibility: HashMap<EndpointId, (bool, ControlEligibilityRevision)>,
    /// 每个 endpoint 的 runtime admission gate。
    pub(super) remote_runtime_admission: HashMap<EndpointId, RuntimeAdmissionState>,
    /// 最近一次权限投影的 identity/relationship authority stamp。
    pub(super) remote_permission_authority_stamps: HashMap<EndpointId, RemotePermissionAuthorityStamp>,
    /// 已激活的远程设备代理：global_device_id → 当前 proxy entry
    pub(super) remote_proxies: HashMap<DeviceId, RemoteProxyEntry>,
    /// 已建立且尚未由 proxy lifecycle 消费的远端 session。
    pub(super) remote_established_sessions: HashMap<DeviceId, EstablishedRemoteDeviceSession>,
    /// AppDb 恢复出的远端关系收敛状态；roster 不能创建或补全这些 proof。
    pub(super) remote_relation_convergence: HashMap<DeviceId, RemoteRelationConvergence>,
    /// 持久层中同一稳定设备落入多个 Zone 时的 fail-closed 启动隔离集合。
    pub(super) remote_relation_quarantine: HashSet<DeviceId>,
    pub(super) remote_relation_wake_revisions: HashMap<EndpointId, u64>,
    /// 每个稳定远端设备已分配的 request generation 高水位；关系删除后仍保留，
    /// 防止迟到 completion 与随后新建的关系代次碰撞。
    pub(super) remote_relation_request_generation_watermarks: HashMap<DeviceId, u64>,
    /// 显式关系提交跨越 DB 与 runtime 注册时持有的 per-device mutation lease。
    pub(super) remote_relation_mutation_leases: HashMap<DeviceId, (uuid::Uuid, std::time::Instant)>,
    /// 每个远程设备最近分配过的 proxy lifecycle identity。
    ///
    /// active proxy 被摘除后仍保留该 watermark，避免同 recovery generation 内更旧的
    /// proxy lifecycle completion 在 map 为空时重新安装运行时状态。session release cleanup
    /// 独立按 `(device_id, proxy_incarnation, session_id)` 收敛，不受该 watermark 门禁。
    pub(super) remote_proxy_incarnation_watermarks: HashMap<DeviceId, ProxyIncarnation>,
    /// 远端代理停止后 release session 失败的待处理记录。
    pub(super) remote_release_failures: HashMap<RemoteSessionReleaseKey, RemoteProxyReleaseFailure>,
    /// EndpointServer 引用（用于获取远端 EndpointClient 创建 RemoteDeviceProxy）
    pub(super) endpoint_server: Option<Arc<crate::endpoint_server::EndpointServer>>,
    /// Stream Token 存储（RemoteDeviceProxy 需要为远端设备生成 token）
    pub(super) relay_store: Option<crate::handler::relay::RemoteStreamRelayStore>,
    /// DeviceAccessCoordinator 引用（用于清理绑定在旧 LocalDevice actor 上的远端 session）
    pub(super) device_access_coordinator: Option<Arc<DeviceAccessCoordinator>>,
    /// 把 2s lifecycle tick 发现的 Revoking 设备交回 controller 串行执行一轮确认式清理。
    pub(super) device_runtime_cleanup_retry_sender: Option<DeviceRuntimeCleanupRetrySender>,
    /// LocalDevice actor 实例计数器。每次 actor 重建时递增。
    pub(super) actor_instance_counter: u64,
    /// 当前默认 LocalDevice actor 实例标识。
    pub(super) default_local_device_instance_id: Option<u64>,
}

impl DeviceManagerState {
    pub(super) fn restore_remote_relations_from_db(&mut self, db: &crate::db::AppDb) -> bool {
        let mut protected_device_ids = self
            .remote_relation_convergence
            .iter()
            .filter(|(_, entry)| {
                matches!(
                    entry.phase(),
                    RemoteRelationPhase::TerminalDeletePending | RemoteRelationPhase::AwaitingSessionRelease
                )
            })
            .map(|(device_id, _)| device_id.clone())
            .collect::<HashSet<_>>();
        protected_device_ids.extend(self.remote_relation_mutation_leases.keys().cloned());
        let Ok(zones) = db.get_all_zone_configs() else {
            tracing::warn!("remote relation startup load failed; relations remain inactive and unavailable");
            return false;
        };
        let mut persisted_relations =
            HashMap::<DeviceId, Vec<(ZoneId, lianyin_share::structs::player_state::RemoteZoneDeviceRelation)>>::new();
        for zone in zones {
            for relation in zone.remote_device_relations {
                persisted_relations
                    .entry(relation.stable_device_id.clone())
                    .or_default()
                    .push((zone.id.clone(), relation));
            }
        }

        self.remote_relation_convergence
            .retain(|device_id, _| protected_device_ids.contains(device_id));
        self.remote_relation_quarantine
            .retain(|device_id| protected_device_ids.contains(device_id));
        for (device_id, mut owners) in persisted_relations {
            if protected_device_ids.contains(&device_id) {
                continue;
            }
            if owners.len() != 1 {
                let mut zone_ids = owners.iter().map(|(zone_id, _)| zone_id.clone()).collect::<Vec<_>>();
                zone_ids.sort();
                tracing::warn!(
                    device_id,
                    ?zone_ids,
                    "duplicate durable remote relations quarantined; no zone selected"
                );
                self.remote_relation_quarantine.insert(device_id);
                continue;
            }
            let (zone_id, relation) = owners.pop().expect("one persisted relation owner");
            self.remote_relation_convergence.insert(
                device_id,
                RemoteRelationConvergence {
                    zone_id,
                    relation,
                    recovery: RecoveryMachine::default(),
                    next_request_generation: 0,
                    upgrade_notice_generation: None,
                    readiness_waiters: Vec::new(),
                },
            );
        }
        true
    }

    #[cfg(test)]
    pub(super) fn restore_inactive_remote_relation(
        &mut self,
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
    ) -> bool {
        if self.remote_relation_quarantine.contains(&relation.stable_device_id) {
            return false;
        }
        self.remote_relation_convergence.insert(
            relation.stable_device_id.clone(),
            RemoteRelationConvergence {
                zone_id,
                relation,
                recovery: RecoveryMachine::default(),
                next_request_generation: 0,
                upgrade_notice_generation: None,
                readiness_waiters: Vec::new(),
            },
        );
        true
    }

    pub(super) fn ensure_committed_remote_relation(
        &mut self,
        db: &crate::db::AppDb,
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
    ) -> bool {
        let device_id = relation.stable_device_id.clone();
        if self.remote_relation_mutation_leases.contains_key(&device_id) {
            return false;
        }
        let Ok(zones) = db.get_all_zone_configs() else {
            tracing::warn!(
                device_id,
                "remote relation exact-owner check failed; keeping current convergence state"
            );
            return false;
        };
        let matches = zones
            .iter()
            .flat_map(|zone| {
                zone.remote_device_relations
                    .iter()
                    .filter(|candidate| candidate.stable_device_id == device_id)
                    .map(move |candidate| (&zone.id, candidate))
            })
            .collect::<Vec<_>>();
        if matches.len() != 1 || matches[0].0 != &zone_id || matches[0].1 != &relation {
            if matches.len() > 1 {
                let mut zone_ids = matches
                    .iter()
                    .map(|(owner_zone_id, _)| (*owner_zone_id).clone())
                    .collect::<Vec<_>>();
                zone_ids.sort();
                tracing::warn!(
                    device_id,
                    ?zone_ids,
                    "duplicate durable remote relations quarantined during exact-owner check"
                );
                self.remote_relation_quarantine.insert(device_id.clone());
                self.remote_relation_convergence.remove(&device_id);
                if let Some(proxy) = self.remote_proxies.remove(&device_id) {
                    proxy
                        .actor
                        .stop(Some("duplicate durable remote relation quarantined".to_string()));
                }
            }
            return false;
        }

        self.remote_relation_quarantine.remove(&device_id);
        match self.remote_relation_convergence.get(&device_id) {
            Some(entry)
                if entry.zone_id == zone_id
                    && entry.relation == relation
                    && entry.phase() != RemoteRelationPhase::TerminalDeletePending =>
            {
                true
            }
            Some(_) => false,
            None => {
                self.remote_relation_convergence.insert(
                    device_id,
                    RemoteRelationConvergence {
                        zone_id,
                        relation,
                        recovery: RecoveryMachine::default(),
                        next_request_generation: 0,
                        upgrade_notice_generation: None,
                        readiness_waiters: Vec::new(),
                    },
                );
                true
            }
        }
    }

    pub(super) fn prepare_existing_explicit_remote_relation(
        &mut self,
        db: &crate::db::AppDb,
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
    ) -> crate::music_player::types::ExplicitRemoteRelationPreparation {
        use crate::music_player::types::ExplicitRemoteRelationPreparation;
        let device_id = relation.stable_device_id.clone();
        // Preserve the attempt already holding this exact relation's lease.
        // Changed/quarantined/deleting relations still take the blocked path.
        if self.remote_relation_mutation_leases.contains_key(&device_id)
            && !self.remote_relation_quarantine.contains(&device_id)
            && self.remote_relation_convergence.get(&device_id).is_some_and(|entry| {
                entry.zone_id == zone_id
                    && entry.relation == relation
                    && entry.phase() != RemoteRelationPhase::TerminalDeletePending
            })
        {
            return ExplicitRemoteRelationPreparation::Busy;
        }
        if !self.ensure_committed_remote_relation(db, zone_id, relation) {
            return ExplicitRemoteRelationPreparation::Blocked;
        }
        let phase = self
            .remote_relation_convergence
            .get(&device_id)
            .expect("successful exact ensure establishes the relation in this DeviceManager turn")
            .phase();
        if matches!(
            phase,
            RemoteRelationPhase::Active | RemoteRelationPhase::AwaitingAttach { .. }
        ) {
            return ExplicitRemoteRelationPreparation::Reused;
        }
        let Some(token) = self.reserve_remote_relation_mutation(&device_id) else {
            return ExplicitRemoteRelationPreparation::Blocked;
        };
        // The explicit operation supersedes an automatic attempt. Invalidate it
        // permanently, including if the new request fails and its lease drops.
        self.remote_relation_convergence
            .get_mut(&device_id)
            .expect("reserving the mutation lease preserves the just-ensured relation")
            .recovery
            .send(RecoveryEvent::Deactivate);
        ExplicitRemoteRelationPreparation::Reserved(token)
    }

    pub(super) fn reserve_remote_relation_mutation(&mut self, device_id: &str) -> Option<uuid::Uuid> {
        if self.remote_relation_delete_pending(device_id)
            || self.remote_relation_mutation_leases.contains_key(device_id)
        {
            return None;
        }
        let token = uuid::Uuid::new_v4();
        let deadline = std::time::Instant::now() + REMOTE_RELATION_MUTATION_LEASE_TTL;
        self.remote_relation_mutation_leases
            .insert(device_id.to_string(), (token, deadline));
        Some(token)
    }

    pub(super) fn cancel_remote_relation_mutation(&mut self, device_id: &str, token: uuid::Uuid) -> bool {
        if self
            .remote_relation_mutation_leases
            .get(device_id)
            .map(|(current_token, _)| *current_token)
            != Some(token)
        {
            return false;
        }
        self.remote_relation_mutation_leases.remove(device_id);
        true
    }

    pub(super) fn expire_remote_relation_mutation_leases(&mut self, now: std::time::Instant) -> usize {
        let before = self.remote_relation_mutation_leases.len();
        self.remote_relation_mutation_leases
            .retain(|_, (_, deadline)| *deadline > now);
        before - self.remote_relation_mutation_leases.len()
    }

    pub(super) fn accept_prepared_default_output(
        &mut self,
        relation: &lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        output: &lianyin_share::structs::request::PreparedDefaultOutput,
    ) -> bool {
        let endpoint = relation.owner_endpoint_id;
        let id = &relation.stable_device_id;
        if super::parse_remote_device_id(id).is_none_or(|(_, stable)| stable != DEFAULT_DEVICE_ID)
            || self.remote_enumerate_eligibility.get(&endpoint) != Some(&true)
            || !self
                .remote_control_eligibility
                .get(&endpoint)
                .is_some_and(|(allowed, _)| *allowed)
            || self.remote_runtime_admission.get(&endpoint) != Some(&RuntimeAdmissionState::Ready)
        {
            return false;
        }
        let Some(full) = self.remote_snapshot_cursors.get(&endpoint).copied() else {
            return false;
        };
        if output.owner_epoch != full.owner_epoch {
            return false;
        }
        let Some(entry) = self.remote_devices.get_mut(id) else {
            return false;
        };
        if entry.endpoint_id != endpoint || entry.info.share_revision != relation.share_revision || !entry.info.enabled
        {
            return false;
        }
        let observed = self
            .prepared_default_output_cursors
            .get(&endpoint)
            .copied()
            .unwrap_or(full);
        if output.sequence <= observed.sequence {
            return entry.info.device_instance_id.as_deref() == Some(output.device_instance_id.as_str());
        }
        // Only promote the same standby output. A different live instance has
        // its own replacement/retirement owner.
        if entry
            .info
            .device_instance_id
            .as_ref()
            .is_some_and(|id| id != &output.device_instance_id)
        {
            return false;
        }
        entry.info.device_instance_id = Some(output.device_instance_id.clone());
        entry.info.status = lianyin_share::structs::player_state::DeviceStatus::Connected;
        self.prepared_default_output_cursors.insert(
            endpoint,
            RemoteSnapshotCursor {
                owner_epoch: output.owner_epoch,
                sequence: output.sequence,
            },
        );
        true
    }

    pub(super) fn register_committed_remote_relation(
        &mut self,
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        device_instance_id: String,
        session_id: String,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
        mutation_token: uuid::Uuid,
    ) -> bool {
        let device_id = relation.stable_device_id.clone();
        if self.remote_relation_delete_pending(&device_id)
            || self
                .remote_relation_mutation_leases
                .get(&device_id)
                .map(|(current_token, _)| *current_token)
                != Some(mutation_token)
        {
            return false;
        }
        self.remote_relation_mutation_leases.remove(&device_id);
        self.remote_relation_quarantine.remove(&device_id);
        let matches_current_roster = self.remote_devices.get(&device_id).is_some_and(|entry| {
            entry.endpoint_id == relation.owner_endpoint_id
                && entry.info.device_instance_id.as_deref() == Some(device_instance_id.as_str())
                && entry.info.share_revision == relation.share_revision
        });
        let installed = matches_current_roster
            && !self.remote_proxies.contains_key(&device_id)
            && self.established_remote_session(&device_id).is_none();
        self.remote_relation_convergence.insert(
            device_id.clone(),
            RemoteRelationConvergence {
                zone_id,
                relation: relation.clone(),
                recovery: {
                    let mut recovery = RecoveryMachine::default();
                    if installed {
                        recovery.send(RecoveryEvent::Established {
                            attach_token: uuid::Uuid::new_v4(),
                        });
                    }
                    recovery
                },
                next_request_generation: 0,
                upgrade_notice_generation: None,
                readiness_waiters: Vec::new(),
            },
        );
        if installed {
            self.remote_established_sessions.insert(
                device_id,
                EstablishedRemoteDeviceSession {
                    endpoint_id: relation.owner_endpoint_id,
                    device_instance_id,
                    share_revision: relation.share_revision,
                    session_id,
                    release_capability,
                },
            );
        }
        installed
    }

    pub(super) fn prepare_committed_remote_relation_replacement(
        &mut self,
        zone_id: &str,
        relation: &lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        mutation_token: uuid::Uuid,
    ) -> Vec<EstablishedRemoteDeviceSession> {
        let device_id = &relation.stable_device_id;
        if self
            .remote_relation_mutation_leases
            .get(device_id)
            .map(|(current_token, _)| *current_token)
            != Some(mutation_token)
        {
            return Vec::new();
        }
        let replacement_is_safe = self.remote_relation_convergence.get(device_id).is_some_and(|entry| {
            entry.phase() != RemoteRelationPhase::TerminalDeletePending
                && entry.zone_id == zone_id
                && entry.relation.stable_device_id == relation.stable_device_id
                && entry.relation.owner_endpoint_id == relation.owner_endpoint_id
        });
        if !replacement_is_safe {
            return Vec::new();
        }

        self.remote_relation_convergence.remove(device_id);
        if let Some(proxy) = self.remote_proxies.remove(device_id) {
            proxy
                .actor
                .stop(Some("same-endpoint committed remote relation replaced".to_string()));
        }
        self.remote_established_sessions.remove(device_id).into_iter().collect()
    }

    #[cfg(test)]
    pub(super) fn remote_relation_is_inactive(&self, device_id: &str) -> bool {
        self.remote_relation_convergence
            .get(device_id)
            .is_some_and(|entry| entry.phase() == RemoteRelationPhase::Inactive)
    }

    pub(super) fn remote_relation_is_inactive_or_awaiting(&self, device_id: &str) -> bool {
        self.remote_relation_convergence.get(device_id).is_some_and(|entry| {
            matches!(
                entry.phase(),
                RemoteRelationPhase::Inactive | RemoteRelationPhase::AwaitingResume { .. }
            )
        })
    }

    pub(super) fn partition_devices_updated_additions(&self, added: Vec<DeviceId>) -> (Vec<DeviceId>, Vec<DeviceId>) {
        let mut direct_zone_added = Vec::new();
        let mut resume_wakes = Vec::new();
        for device_id in added {
            if self.remote_relation_quarantine.contains(&device_id) {
                continue;
            }
            if self.remote_relation_convergence.contains_key(&device_id) {
                resume_wakes.push(device_id);
            } else {
                direct_zone_added.push(device_id);
            }
        }
        (direct_zone_added, resume_wakes)
    }

    pub(super) fn unavailable_default_relation(
        &self,
        zone_id: &str,
        device_id: &str,
    ) -> Option<&RemoteRelationConvergence> {
        if super::parse_remote_device_id(device_id).is_none_or(|(_, stable)| stable != DEFAULT_DEVICE_ID)
            || self.remote_relation_quarantine.contains(device_id)
            || self.remote_relation_mutation_leases.contains_key(device_id)
        {
            return None;
        }
        let entry = self.remote_relation_convergence.get(device_id)?;
        let endpoint = entry.relation.owner_endpoint_id;
        if entry.zone_id != zone_id || !super::DeviceManager::remote_endpoint_execution_allowed(self, endpoint) {
            return None;
        }
        let viewer = self.endpoint_server.as_ref()?.id();
        let roster = &self.remote_devices.get(device_id)?.info;
        (roster.device_instance_id.is_none()
            && roster.enabled
            && roster.revocation_state == lianyin_share::structs::player_state::DeviceRevocationState::Idle
            && roster.share_intent == lianyin_share::structs::player_state::LocalShareIntent::Shared
            && roster.share_revision == entry.relation.share_revision
            && !roster.occupancy.is_occupied_by_other(endpoint, viewer))
        .then_some(entry)
    }

    pub(super) fn has_current_default_preparation(&self, device_id: &str) -> bool {
        self.remote_relation_convergence.get(device_id).is_some_and(|entry| {
            entry.readiness_waiters.iter().any(|waiter| {
                !waiter.reply.is_closed()
                    && matches!(&waiter.kind,
                        helpers::RemoteRelationWait::DefaultPreparation(cancellation) if !cancellation.is_cancelled()
                    )
            })
        })
    }

    pub(super) fn finish_default_preparation(&mut self, device_id: &str, succeeded: bool) {
        if let Some(entry) = self.remote_relation_convergence.get_mut(device_id) {
            for waiter in std::mem::take(&mut entry.readiness_waiters) {
                if let helpers::RemoteRelationWait::DefaultPreparation(cancellation) = waiter.kind {
                    let _ = waiter.reply.send(succeeded && !cancellation.is_cancelled());
                } else {
                    entry.readiness_waiters.push(waiter);
                }
            }
        }
    }

    pub(super) fn begin_remote_relation_resume(
        &mut self,
        device_id: &str,
        endpoint_id: EndpointId,
        device_instance_id: &str,
        wake_revision: u64,
    ) -> Option<RemoteRelationResumeAttempt> {
        if self.remote_relation_mutation_leases.contains_key(device_id) {
            return None;
        }
        if self.remote_runtime_admission.get(&endpoint_id) != Some(&RuntimeAdmissionState::Ready) {
            return None;
        }
        let recovery_generation = *self.remote_recovery_generations.get(&endpoint_id)?;
        let (control_allowed, control_revision) = *self.remote_control_eligibility.get(&endpoint_id)?;
        if !control_allowed {
            return None;
        }
        let entry = self.remote_relation_convergence.get_mut(device_id)?;
        if entry.phase() != RemoteRelationPhase::Inactive || entry.relation.owner_endpoint_id != endpoint_id {
            return None;
        }
        let roster = self.remote_devices.get(device_id)?;
        let expected_instance = (!device_instance_id.is_empty()).then_some(device_instance_id);
        if roster.endpoint_id != endpoint_id || roster.info.device_instance_id.as_deref() != expected_instance {
            return None;
        }
        let allocated = entry
            .next_request_generation
            .max(
                self.remote_relation_request_generation_watermarks
                    .get(device_id)
                    .copied()
                    .unwrap_or_default(),
            )
            .checked_add(1)?;
        entry.next_request_generation = allocated;
        self.remote_relation_request_generation_watermarks
            .insert(device_id.to_string(), allocated);
        let attempt = RemoteRelationResumeAttempt {
            zone_id: entry.zone_id.clone(),
            relation: entry.relation.clone(),
            device_instance_id: device_instance_id.to_string(),
            recovery_generation,
            control_revision,
            request_generation: entry.next_request_generation,
            wake_revision,
        };
        entry.recovery.send(RecoveryEvent::Resume {
            request_generation: attempt.request_generation,
            wake_revision,
        });
        Some(attempt)
    }

    fn remote_relation_attempt_matches_current_relation(&self, attempt: &RemoteRelationResumeAttempt) -> bool {
        let device_id = &attempt.relation.stable_device_id;
        let Some(entry) = self.remote_relation_convergence.get(device_id) else {
            return false;
        };
        entry.phase()
            == (RemoteRelationPhase::AwaitingResume {
                request_generation: attempt.request_generation,
                wake_revision: attempt.wake_revision,
            })
            && entry.zone_id == attempt.zone_id
            && entry.relation == attempt.relation
            && self
                .remote_recovery_generations
                .get(&attempt.relation.owner_endpoint_id)
                == Some(&attempt.recovery_generation)
            && self.remote_control_eligibility.get(&attempt.relation.owner_endpoint_id)
                == Some(&(true, attempt.control_revision))
            && self.remote_runtime_admission.get(&attempt.relation.owner_endpoint_id)
                == Some(&RuntimeAdmissionState::Ready)
            && self.remote_devices.get(device_id).is_some_and(|roster| {
                roster.endpoint_id == attempt.relation.owner_endpoint_id
                    && (attempt.device_instance_id.is_empty()
                        || roster.info.device_instance_id.as_deref() == Some(attempt.device_instance_id.as_str()))
            })
    }

    fn remote_relation_attempt_matches_current_revision(&self, attempt: &RemoteRelationResumeAttempt) -> bool {
        self.remote_devices
            .get(&attempt.relation.stable_device_id)
            .is_some_and(|roster| roster.info.share_revision == attempt.relation.share_revision)
    }

    pub(super) fn remote_relation_attempt_is_current(&self, attempt: &RemoteRelationResumeAttempt) -> bool {
        self.remote_relation_attempt_matches_current_relation(attempt)
            && self.remote_relation_attempt_matches_current_revision(attempt)
            && (!attempt.device_instance_id.is_empty()
                || self.has_current_default_preparation(&attempt.relation.stable_device_id))
            && self
                .remote_relation_wake_revisions
                .get(&attempt.relation.owner_endpoint_id)
                == Some(&attempt.wake_revision)
    }

    /// Report a protocol mismatch once per connection while retaining the relation for recovery.
    pub(super) fn recovery_upgrade_warning(
        &mut self,
        attempt: &RemoteRelationResumeAttempt,
    ) -> Option<lianyin_share::structs::emit::WarningMsg> {
        if !self.remote_relation_attempt_is_current(attempt) {
            return None;
        }
        let device_id = &attempt.relation.stable_device_id;
        let entry = self.remote_relation_convergence.get_mut(device_id)?;
        if entry.upgrade_notice_generation == Some(attempt.recovery_generation) {
            return None;
        }
        let device = &self.remote_devices.get(device_id)?.info;
        entry.upgrade_notice_generation = Some(attempt.recovery_generation);
        Some(lianyin_share::structs::emit::WarningMsg {
            i18n_key: "zone-output-recovery-upgrade".into(),
            args: [(
                "device".into(),
                device.nickname.clone().unwrap_or_else(|| device.name.clone()),
            )]
            .into(),
        })
    }

    pub(super) fn complete_remote_relation_resume(
        &mut self,
        attempt: RemoteRelationResumeAttempt,
        response: lianyin_share::structs::request::DeviceSessionResponse,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
    ) -> bool {
        let device_id = attempt.relation.stable_device_id.clone();
        if !self.remote_relation_attempt_is_current(&attempt) {
            return false;
        }
        if self.remote_relation_mutation_leases.contains_key(&device_id) {
            return false;
        }
        let Some(entry) = self.remote_relation_convergence.get_mut(&device_id) else {
            return false;
        };
        let lianyin_share::structs::request::DeviceSessionResponse::ResumeEstablished {
            session_id,
            share_revision,
            ..
        } = response
        else {
            return false;
        };
        if share_revision != attempt.relation.share_revision {
            return false;
        }
        self.remote_established_sessions.insert(
            device_id,
            EstablishedRemoteDeviceSession {
                endpoint_id: attempt.relation.owner_endpoint_id,
                device_instance_id: attempt.device_instance_id,
                share_revision,
                session_id,
                release_capability,
            },
        );
        entry.recovery.send(RecoveryEvent::Established {
            attach_token: uuid::Uuid::new_v4(),
        });
        for waiter in std::mem::take(&mut entry.readiness_waiters) {
            if matches!(
                waiter.kind,
                helpers::RemoteRelationWait::Ready {
                    readiness: RemoteRelationReadiness::SessionEstablished,
                    ..
                }
            ) {
                let _ = waiter.reply.send(true);
            } else if !waiter.reply.is_closed() {
                entry.readiness_waiters.push(waiter);
            }
        }
        true
    }

    pub(super) fn complete_remote_relation_terminal(
        &mut self,
        attempt: RemoteRelationResumeAttempt,
        response: lianyin_share::structs::request::DeviceSessionResponse,
        delete_succeeded: bool,
    ) -> bool {
        let device_id = attempt.relation.stable_device_id.clone();
        let rejected = match &response {
            lianyin_share::structs::request::DeviceSessionResponse::Rejected(rejected)
                if rejected.action == lianyin_share::structs::request::DeviceRestoreAction::TerminalRemoveRelation =>
            {
                rejected
            }
            _ => return false,
        };
        if !self.remote_relation_attempt_matches_current_relation(&attempt) {
            let endpoint_id = attempt.relation.owner_endpoint_id;
            let current_phase = self
                .remote_relation_convergence
                .get(&device_id)
                .map(|entry| entry.phase());
            let current_wake_revision = self.remote_relation_wake_revisions.get(&endpoint_id).copied();
            let current_recovery_generation = self.remote_recovery_generations.get(&endpoint_id).copied();
            let current_control_eligibility = self.remote_control_eligibility.get(&endpoint_id).copied();
            tracing::warn!(
                event = "remote_relation_terminal_completion_rejected_as_stale",
                endpoint_id = %endpoint_id,
                device_id = %device_id,
                rejection_reason = ?rejected.reason,
                attempt_request_generation = attempt.request_generation,
                attempt_wake_revision = attempt.wake_revision,
                current_wake_revision = ?current_wake_revision,
                attempt_recovery_generation = ?attempt.recovery_generation,
                current_recovery_generation = ?current_recovery_generation,
                attempt_control_revision = ?attempt.control_revision,
                current_control_eligibility = ?current_control_eligibility,
                current_phase = ?current_phase,
                "Terminal remote relation completion did not match the current convergence attempt"
            );
            return false;
        }
        if self.remote_relation_mutation_leases.contains_key(&device_id) {
            return false;
        }
        let Some(entry) = self.remote_relation_convergence.get_mut(&device_id) else {
            return false;
        };
        tracing::info!(
            event = "remote_relation_terminal_cleanup_started",
            endpoint_id = %attempt.relation.owner_endpoint_id,
            device_id = %device_id,
            rejection_reason = ?rejected.reason,
            request_generation = attempt.request_generation,
            wake_revision = attempt.wake_revision,
            "Current terminal remote relation rejection started cleanup"
        );
        entry.recovery.send(RecoveryEvent::Terminal(attempt));
        if delete_succeeded {
            self.remote_relation_convergence.remove(&device_id);
        }
        true
    }

    pub(super) fn take_established_remote_session(
        &mut self,
        device_id: &str,
    ) -> Option<EstablishedRemoteDeviceSession> {
        self.remote_established_sessions.remove(device_id)
    }

    pub(super) fn deactivate_remote_relation(&mut self, device_id: &str) -> Option<EstablishedRemoteDeviceSession> {
        if let Some(entry) = self.remote_relation_convergence.get_mut(device_id) {
            // Generic invalidation ends control waiters even while the original
            // release phase must remain intact for its resource acknowledgement.
            entry.readiness_waiters.clear();
            if matches!(
                entry.phase(),
                RemoteRelationPhase::Active
                    | RemoteRelationPhase::AwaitingAttach { .. }
                    | RemoteRelationPhase::AwaitingResume { .. }
            ) {
                entry.recovery.send(RecoveryEvent::Deactivate);
            }
        }
        self.remote_established_sessions.remove(device_id)
    }

    pub(super) fn deactivate_remote_relations_for_endpoint(
        &mut self,
        endpoint_id: EndpointId,
    ) -> Vec<EstablishedRemoteDeviceSession> {
        let device_ids: Vec<DeviceId> = self
            .remote_relation_convergence
            .iter()
            .filter(|(_, entry)| entry.relation.owner_endpoint_id == endpoint_id)
            .map(|(device_id, _)| device_id.clone())
            .collect();
        device_ids
            .into_iter()
            .filter_map(|device_id| self.deactivate_remote_relation(&device_id))
            .collect()
    }

    pub(super) fn advance_remote_relation_wake_revision(
        &mut self,
        endpoint_id: EndpointId,
    ) -> std::result::Result<u64, Vec<EstablishedRemoteDeviceSession>> {
        let current = self
            .remote_relation_wake_revisions
            .get(&endpoint_id)
            .copied()
            .unwrap_or_default();
        let Some(next) = current.checked_add(1) else {
            self.remote_relation_wake_revisions.remove(&endpoint_id);
            return Err(self.deactivate_remote_relations_for_endpoint(endpoint_id));
        };
        self.remote_relation_wake_revisions.insert(endpoint_id, next);
        Ok(next)
    }

    #[cfg(test)]
    pub(super) fn forget_remote_relation(&mut self, device_id: &str) -> Option<EstablishedRemoteDeviceSession> {
        if self.remote_relation_delete_pending(device_id) {
            return None;
        }
        self.remote_relation_convergence.remove(device_id);
        self.remote_established_sessions.remove(device_id)
    }

    pub(super) fn remote_relation_delete_pending(&self, device_id: &str) -> bool {
        self.remote_relation_convergence
            .get(device_id)
            .is_some_and(|entry| entry.phase() == RemoteRelationPhase::TerminalDeletePending)
    }

    pub(super) fn remote_relation_delete_pending_for(
        &self,
        owner_endpoint_id: EndpointId,
        stable_device_id: &str,
    ) -> bool {
        self.remote_relation_convergence
            .get(stable_device_id)
            .is_some_and(|entry| {
                entry.phase() == RemoteRelationPhase::TerminalDeletePending
                    && entry.relation.owner_endpoint_id == owner_endpoint_id
                    && entry.relation.stable_device_id == stable_device_id
            })
    }

    #[cfg(test)]
    pub(super) fn complete_terminal_relation_delete(&mut self, device_id: &str, delete_succeeded: bool) -> bool {
        if !delete_succeeded || !self.remote_relation_delete_pending(device_id) {
            return false;
        }
        self.remote_relation_convergence.remove(device_id);
        true
    }

    pub(super) fn terminal_relation_cleanup_attempts(&self) -> Vec<RemoteRelationResumeAttempt> {
        self.remote_relation_convergence
            .values()
            .filter(|entry| entry.phase() == RemoteRelationPhase::TerminalDeletePending)
            .filter_map(|entry| entry.recovery.terminal().map(|(attempt, _)| attempt.clone()))
            .collect()
    }

    pub(super) fn terminal_relation_cleanup_attempt_is_current(&self, attempt: &RemoteRelationResumeAttempt) -> bool {
        self.remote_relation_convergence
            .get(&attempt.relation.stable_device_id)
            .is_some_and(|entry| {
                entry.phase() == RemoteRelationPhase::TerminalDeletePending
                    && entry.zone_id == attempt.zone_id
                    && entry.relation == attempt.relation
                    && entry.recovery.terminal().is_some_and(|(current, _)| current == attempt)
            })
    }

    pub(super) fn terminal_relation_cleanup_progress(
        &self,
        attempt: &RemoteRelationResumeAttempt,
    ) -> Option<TerminalRemoteRelationCleanupProgress> {
        self.terminal_relation_cleanup_attempt_is_current(attempt)
            .then_some(())
            .and_then(|()| {
                self.remote_relation_convergence[&attempt.relation.stable_device_id]
                    .recovery
                    .terminal()
                    .map(|(_, progress)| progress)
            })
    }

    pub(super) fn begin_terminal_relation_cleanup(
        &mut self,
        attempt: &RemoteRelationResumeAttempt,
        expected_progress: TerminalRemoteRelationCleanupProgress,
    ) -> bool {
        if !self.terminal_relation_cleanup_attempt_is_current(attempt) {
            return false;
        }
        let entry = self
            .remote_relation_convergence
            .get_mut(&attempt.relation.stable_device_id)
            .expect("current terminal cleanup entry");
        entry
            .recovery
            .send(RecoveryEvent::BeginCleanup(expected_progress))
            .accepted
    }

    pub(super) fn advance_terminal_relation_cleanup(
        &mut self,
        attempt: &RemoteRelationResumeAttempt,
        expected_progress: TerminalRemoteRelationCleanupProgress,
        next_progress: TerminalRemoteRelationCleanupProgress,
    ) -> bool {
        if !self.terminal_relation_cleanup_attempt_is_current(attempt) {
            return false;
        }
        let entry = self
            .remote_relation_convergence
            .get_mut(&attempt.relation.stable_device_id)
            .expect("current terminal cleanup entry");
        entry
            .recovery
            .send(RecoveryEvent::AdvanceCleanup {
                expected: expected_progress,
                next: next_progress,
            })
            .accepted
    }

    pub(super) fn reset_terminal_relation_cleanup_retry(&mut self, attempt: &RemoteRelationResumeAttempt) -> bool {
        if !self.terminal_relation_cleanup_attempt_is_current(attempt) {
            return false;
        }
        let entry = self
            .remote_relation_convergence
            .get_mut(&attempt.relation.stable_device_id)
            .expect("current terminal cleanup entry");
        entry.recovery.send(RecoveryEvent::RetryCleanup).accepted
    }

    pub(super) fn complete_terminal_relation_delete_for(
        &mut self,
        attempt: &RemoteRelationResumeAttempt,
        outcome: crate::db::TerminalRemoteMemberDeleteOutcome,
    ) -> bool {
        if !matches!(
            outcome,
            crate::db::TerminalRemoteMemberDeleteOutcome::Deleted
                | crate::db::TerminalRemoteMemberDeleteOutcome::AlreadyAbsent
        ) || !self.terminal_relation_cleanup_attempt_is_current(attempt)
        {
            return false;
        }
        self.remote_relation_convergence
            .remove(&attempt.relation.stable_device_id);
        true
    }

    pub(super) fn complete_remote_relation_retryable(&mut self, attempt: RemoteRelationResumeAttempt) -> bool {
        let device_id = &attempt.relation.stable_device_id;
        let Some(entry) = self.remote_relation_convergence.get_mut(device_id) else {
            return false;
        };
        let current = entry.phase()
            == (RemoteRelationPhase::AwaitingResume {
                request_generation: attempt.request_generation,
                wake_revision: attempt.wake_revision,
            })
            && entry.zone_id == attempt.zone_id
            && entry.relation == attempt.relation;
        current && entry.recovery.send(RecoveryEvent::Retryable).resume_wake
    }

    /// Return the Zone only for a current success or a retained attach wake.
    /// The caller reconciles success or consumes that wake through current gates.
    pub(super) fn complete_remote_relation_attach(
        &mut self,
        device_id: &str,
        attach_token: uuid::Uuid,
        succeeded: bool,
    ) -> Option<ZoneId> {
        let Some(entry) = self.remote_relation_convergence.get_mut(device_id) else {
            return None;
        };
        if entry.phase() != (RemoteRelationPhase::AwaitingAttach { attach_token }) {
            return None;
        }
        let effects = entry.recovery.send(RecoveryEvent::Attached { succeeded });
        for waiter in std::mem::take(&mut entry.readiness_waiters) {
            let helpers::RemoteRelationWait::Ready {
                readiness,
                attach_token: expected,
                wait_for_recovery,
            } = &waiter.kind
            else {
                if !waiter.reply.is_closed() {
                    entry.readiness_waiters.push(waiter);
                }
                continue;
            };
            let current = expected.is_none_or(|token| token == attach_token);
            if current && !succeeded && effects.attach_wake && *wait_for_recovery && !waiter.reply.is_closed() {
                entry.readiness_waiters.push(waiter);
            } else {
                let _ = waiter
                    .reply
                    .send(current && (*readiness == RemoteRelationReadiness::SessionEstablished || succeeded));
            }
        }
        if succeeded || effects.attach_wake {
            return Some(entry.zone_id.clone());
        }
        None
    }

    pub(super) fn awaiting_remote_relation_attaches(
        &self,
        endpoint_id: EndpointId,
    ) -> Vec<(ZoneId, DeviceId, uuid::Uuid)> {
        self.remote_relation_convergence
            .iter()
            .filter_map(|(device_id, entry)| {
                let RemoteRelationPhase::AwaitingAttach { attach_token } = entry.phase() else {
                    return None;
                };
                (entry.relation.owner_endpoint_id == endpoint_id)
                    .then(|| (entry.zone_id.clone(), device_id.clone(), attach_token))
            })
            .collect()
    }

    pub(super) fn remote_relation_attach_token(&self, device_id: &str) -> Option<uuid::Uuid> {
        let entry = self.remote_relation_convergence.get(device_id)?;
        let RemoteRelationPhase::AwaitingAttach { attach_token } = entry.phase() else {
            return None;
        };
        Some(attach_token)
    }

    #[cfg(test)]
    pub(super) fn install_established_remote_session(
        &mut self,
        device_id: DeviceId,
        session: EstablishedRemoteDeviceSession,
    ) {
        self.remote_established_sessions.insert(device_id, session);
    }

    pub(super) fn established_remote_session(&self, device_id: &str) -> Option<&EstablishedRemoteDeviceSession> {
        self.remote_established_sessions.get(device_id)
    }

    #[cfg(not(feature = "local-preview"))]
    pub(super) fn reserve_established_remote_session(
        &mut self,
        device_id: &str,
        endpoint_id: EndpointId,
        device_instance_id: Option<&str>,
        share_revision: u64,
    ) -> Option<EstablishedRemoteDeviceSession> {
        let matches = self.remote_established_sessions.get(device_id).is_some_and(|session| {
            session.endpoint_id == endpoint_id
                && Some(session.device_instance_id.as_str()) == device_instance_id
                && session.share_revision == share_revision
        });
        matches
            .then(|| self.remote_established_sessions.remove(device_id))
            .flatten()
    }

    #[cfg(not(feature = "local-preview"))]
    pub(super) fn return_established_remote_session(
        &mut self,
        device_id: DeviceId,
        session: EstablishedRemoteDeviceSession,
    ) {
        self.remote_established_sessions.insert(device_id, session);
    }

    pub(super) fn record_remote_release_failure(
        &mut self,
        actor_id: ractor::ActorId,
        device_id: DeviceId,
        proxy_incarnation: ProxyIncarnation,
        session_id: String,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
        output_reservation: Option<PreciseOutputReservation>,
        status: Option<u16>,
        category: RemoteReleaseFailureCategory,
        retryable: bool,
        message: String,
    ) {
        let key = RemoteSessionReleaseKey {
            device_id,
            proxy_incarnation,
            session_id,
        };
        let attempts = self
            .remote_release_failures
            .get(&key)
            .map(|failure| failure.attempts.saturating_add(1))
            .unwrap_or(1);
        let updated_at_ms = Self::release_failure_now_ms();
        let retryable = retryable && attempts < REMOTE_RELEASE_FAILURE_MAX_ATTEMPTS;
        let next_retry_after_ms =
            retryable.then_some(updated_at_ms.saturating_add(REMOTE_RELEASE_FAILURE_RETRY_DELAY_MS));
        self.remote_release_failures.insert(
            key,
            RemoteProxyReleaseFailure {
                actor_id,
                release_capability,
                output_reservation,
                status,
                category,
                message,
                attempts,
                updated_at_ms,
                next_retry_after_ms,
                retryable,
                in_flight: false,
            },
        );
        self.prune_remote_release_failures();
    }

    pub(super) fn clear_remote_release_failure(
        &mut self,
        device_id: &DeviceId,
        proxy_incarnation: ProxyIncarnation,
        session_id: &str,
    ) -> Option<RemoteProxyReleaseFailure> {
        self.remote_release_failures.remove(&RemoteSessionReleaseKey {
            device_id: device_id.clone(),
            proxy_incarnation,
            session_id: session_id.to_string(),
        })
    }

    pub(super) fn remote_release_failure(
        &self,
        device_id: &DeviceId,
        proxy_incarnation: ProxyIncarnation,
        session_id: &str,
    ) -> Option<&RemoteProxyReleaseFailure> {
        self.remote_release_failures.get(&RemoteSessionReleaseKey {
            device_id: device_id.clone(),
            proxy_incarnation,
            session_id: session_id.to_string(),
        })
    }

    pub(super) fn begin_remote_release_retries(&mut self, now_ms: u64) -> Vec<RemoteSessionReleaseRetry> {
        let ready_keys: Vec<RemoteSessionReleaseKey> = self
            .remote_release_failures
            .iter()
            .filter(|(_, failure)| {
                failure.next_retry_after_ms.is_some_and(|next_retry_after_ms| {
                    failure.retryable && !failure.in_flight && next_retry_after_ms <= now_ms
                })
            })
            .map(|(key, _)| key.clone())
            .collect();

        ready_keys
            .into_iter()
            .filter_map(|key| {
                let failure = self.remote_release_failures.get_mut(&key)?;
                failure.in_flight = true;
                failure.next_retry_after_ms = None;
                Some(RemoteSessionReleaseRetry {
                    device_id: key.device_id,
                    proxy_incarnation: key.proxy_incarnation,
                    session_id: key.session_id,
                    release_capability: failure.release_capability.clone(),
                })
            })
            .collect()
    }

    /// A new verified communication fact reopens the existing finite release
    /// budget only for the exact proxy whose relation is waiting. Healthy and
    /// unrelated terminal failures are not retried by this playback trigger.
    pub(super) fn rearm_recovering_session_releases(&mut self, endpoint_id: EndpointId) {
        for (key, failure) in &mut self.remote_release_failures {
            let waiting = self
                .remote_relation_convergence
                .get(&key.device_id)
                .is_some_and(|entry| {
                    entry.relation.owner_endpoint_id == endpoint_id
                        && entry.recovery.releasing_proxy() == Some((failure.actor_id, key.proxy_incarnation))
                });
            if waiting
                && matches!(
                    failure.category,
                    RemoteReleaseFailureCategory::Transport | RemoteReleaseFailureCategory::RetryableStatus
                )
            {
                // Refresh the remaining budget even while the last old attempt
                // is in flight. Keep that request exclusive; its result will
                // schedule any next retry using the refreshed budget.
                failure.attempts = 0;
                failure.retryable = true;
                failure.next_retry_after_ms = (!failure.in_flight).then_some(0);
            }
        }
    }

    pub(super) fn complete_remote_release_retry_failure(
        &mut self,
        device_id: &DeviceId,
        proxy_incarnation: ProxyIncarnation,
        session_id: &str,
        status: Option<u16>,
        category: RemoteReleaseFailureCategory,
        retryable: bool,
        message: String,
    ) -> bool {
        let key = RemoteSessionReleaseKey {
            device_id: device_id.clone(),
            proxy_incarnation,
            session_id: session_id.to_string(),
        };
        let Some(failure) = self.remote_release_failures.get_mut(&key) else {
            return false;
        };
        if !failure.in_flight {
            return false;
        }

        failure.attempts = failure.attempts.saturating_add(1);
        failure.status = status;
        failure.category = category;
        failure.message = message;
        failure.updated_at_ms = Self::release_failure_now_ms();
        failure.retryable = retryable && failure.attempts < REMOTE_RELEASE_FAILURE_MAX_ATTEMPTS;
        failure.next_retry_after_ms = failure.retryable.then_some(
            failure
                .updated_at_ms
                .saturating_add(REMOTE_RELEASE_FAILURE_RETRY_DELAY_MS),
        );
        failure.in_flight = false;
        true
    }

    fn prune_remote_release_failures(&mut self) {
        if self.remote_release_failures.len() <= REMOTE_RELEASE_FAILURE_CAP {
            return;
        }

        let mut entries: Vec<(RemoteSessionReleaseKey, u64)> = self
            .remote_release_failures
            .iter()
            .filter(|(key, failure)| {
                !self
                    .remote_relation_convergence
                    .get(&key.device_id)
                    .is_some_and(|entry| {
                        entry.recovery.releasing_proxy() == Some((failure.actor_id, key.proxy_incarnation))
                    })
            })
            .map(|(key, failure)| (key.clone(), failure.updated_at_ms))
            .collect();
        entries.sort_by_key(|(_, updated_at_ms)| *updated_at_ms);
        let remove_count = self.remote_release_failures.len() - REMOTE_RELEASE_FAILURE_CAP;
        for (key, _) in entries.into_iter().take(remove_count) {
            self.remote_release_failures.remove(&key);
        }
    }

    pub(super) fn release_failure_now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or_default()
    }
}
