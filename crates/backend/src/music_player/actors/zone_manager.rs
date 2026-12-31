//! ZoneManager - Zone 管理 Actor
//!
//! # 功能职责
//!
//! ZoneManager 管理所有播放区域的生命周期，是区域管理的中心组件。
//!
//! 主要功能：
//! - 创建和删除 Zone
//! - 从数据库加载和保存 Zone 配置
//! - 维护当前活动 Zone
//! - 维护 Zone 排序（通过 sort_order 确保每次启动后顺序一致）
//!
//! # 初始化逻辑
//!
//! 1. 始终存在一个"默认 Zone"（id=DEFAULT_ZONE_ID, name=DEFAULT_ZONE_NAME）
//! 2. 默认 Zone 绑定 DEFAULT_DEVICE_ID，自动跟随系统默认音频输出设备
//! 3. 新 Zone 由用户手动创建并绑定指定设备
//! 4. 不再为每个未分配设备自动创建 Zone
//!
//! # Zone 排序
//!
//! - 默认 Zone 的 sort_order = 0，始终排在最前
//! - 新创建的 Zone 的 sort_order = 当前最大值 + 1
//! - sort_order 持久化到数据库，确保跨重启一致

use anyhow::Result;
use ractor::{Actor, ActorProcessingErr, ActorRef, ActorStatus, call};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use uuid::Uuid;

use crate::music_player::types::{
    AudioDeviceInfo, CommittedAuthorityBundle, CommittedZoneSyncSnapshot, DeviceId, DeviceManagerMessage,
    LiveZoneInfoResult, PendingZoneOutputRouteDelivery, PlaybackLoopMode, PlaybackState, ZoneConfig, ZoneDeliveryEpoch,
    ZoneExactPlaybackSeedPublication, ZoneId, ZoneIncarnationId, ZoneInfo, ZoneLifetimeId, ZoneManagerMessage,
    ZoneMessage, ZoneOutputRouteDeliveryEnvelope, ZoneOutputRouteDeliveryTermination, ZoneStartupAbortFence,
    ZoneStartupClosedReason, ZoneStartupFatalCleanupLatch, ZoneStartupLoadFailure, ZoneStartupPlaybackSeed,
    ZoneStartupReconcileOutcome, ZoneStartupRestoreInput,
};
use lianyin_share::structs::emit::EmitSenderTrait;
use lianyin_share::structs::player_state::{
    DEFAULT_DEVICE_ID, DEFAULT_ZONE_ID, DEFAULT_ZONE_NAME, QueuePlaybackState, ZoneAuthoritySummary,
    ZoneCapabilitySnapshot, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneSyncSnapshot, ZoneSyncState,
    ZoneTransportPreference,
};
use lianyin_share::structs::playlist_order::PersistedZoneWorkspaceState;
use lianyin_share::structs::query::PlayCursor;
use std::sync::Arc;

use super::{EndpointClockRegistryMessage, Zone, ZoneArguments};

mod helpers;

mod authority;
mod client_members;

mod restore;
mod shared_observation;

const LIVE_ZONE_QUERY_TIMEOUT: Duration = Duration::from_millis(100);
const STARTUP_RPC_TIMEOUT: Duration = Duration::from_secs(5);
const STARTUP_STOP_TIMEOUT: Duration = Duration::from_secs(2);

async fn prepare_zone_delete_with_timeout(zone: &ActorRef<ZoneMessage>) -> Result<()> {
    match tokio::time::timeout(STARTUP_RPC_TIMEOUT, async {
        call!(zone, |reply| ZoneMessage::PrepareDelete { reply })
    })
    .await
    {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(error))) => Err(anyhow::anyhow!(error)),
        Ok(Err(error)) => Err(anyhow::anyhow!("Zone cleanup barrier call failed: {error}")),
        Err(_) => Err(anyhow::anyhow!(
            "Zone cleanup barrier timed out after {}ms",
            STARTUP_RPC_TIMEOUT.as_millis()
        )),
    }
}

async fn set_zone_delete_suppression_with_timeout(zone: &ActorRef<ZoneMessage>, suppressed: bool) -> Result<()> {
    match tokio::time::timeout(STARTUP_RPC_TIMEOUT, async {
        call!(zone, |reply| ZoneMessage::SetCommittedSyncPersistenceSuppressed {
            suppressed,
            reply,
        })
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(anyhow::anyhow!("Zone delete suppression call failed: {error}")),
        Err(_) => Err(anyhow::anyhow!(
            "Zone delete suppression call timed out after {}ms",
            STARTUP_RPC_TIMEOUT.as_millis()
        )),
    }
}

mod state;

// Re-exports from sub-modules for the main file scope and sibling modules
use authority::{AuthorityRebuildPolicy, rebuild_committed_authority_bundle};
use helpers::{repair_illegal_android_default_bindings, sanitize_control_authority_state};
#[cfg(test)]
use restore::select_workspace_restore_queue;
use restore::{
    emit_repaired_default_binding_warnings, normalized_restored_playback_state, restore_play_cursor,
    restore_playback_progress, select_playback_restore_queue,
};
use state::{ZoneLoadState, ZoneManagerState};

/// ZoneManager Actor
///
/// 管理所有播放区域的生命周期。
pub(crate) struct ZoneManager;

fn retry_pending_output_route_failures(state: &ZoneManagerState) {
    if let Some(device_manager) = &state.device_manager {
        let _ = device_manager.cast(DeviceManagerMessage::RetryOutputRouteFailureDeliveries);
    }
}

fn terminate_zone_output_route_deliveries(state: &ZoneManagerState, zone_id: ZoneId, owner: state::ZoneDeliveryOwner) {
    if let Some(device_manager) = &state.device_manager {
        let _ = device_manager.cast(DeviceManagerMessage::OutputRouteDeliveriesTerminated(
            ZoneOutputRouteDeliveryTermination {
                zone_id,
                zone_lifetime_id: owner.zone_lifetime_id,
                zone_incarnation_id: owner.zone_incarnation_id,
            },
        ));
    }
}

fn forward_output_route_delivery(
    state: &mut ZoneManagerState,
    myself: &ActorRef<ZoneManagerMessage>,
    delivery: PendingZoneOutputRouteDelivery,
    acknowledge_to: ActorRef<DeviceManagerMessage>,
    control_authority_revision: u64,
) -> bool {
    if let Some(termination) = state.retiring_zone_lifetimes.get(&delivery.zone_lifetime_id) {
        let _ = acknowledge_to.cast(DeviceManagerMessage::OutputRouteDeliveriesTerminated(
            termination.clone(),
        ));
        return false;
    }
    let Some(owner) = state.current_zone_delivery_owner(&delivery.zone_id, delivery.zone_lifetime_id) else {
        return false;
    };
    let Some(zone) = state.zones.get(&delivery.zone_id).cloned() else {
        return false;
    };
    if let Some(existing) = state.pending_output_route_acknowledgements.get(&delivery.epoch)
        && existing.delivery != delivery
    {
        return false;
    }
    state.pending_output_route_acknowledgements.insert(
        delivery.epoch,
        state::PendingOutputRouteAcknowledgement {
            delivery: delivery.clone(),
            acknowledge_to,
            ready_commit_granted: false,
        },
    );
    let envelope = ZoneOutputRouteDeliveryEnvelope {
        delivery,
        zone_incarnation_id: owner.zone_incarnation_id,
    };
    zone.cast(ZoneMessage::OutputRouteDelivery {
        envelope,
        acknowledge_to: myself.clone(),
        control_authority_revision,
    })
    .is_ok()
}

fn consume_output_route_delivery(state: &mut ZoneManagerState, envelope: ZoneOutputRouteDeliveryEnvelope) -> bool {
    if !state.delivery_envelope_is_current(&envelope) {
        return false;
    }
    let Some(pending) = state
        .pending_output_route_acknowledgements
        .get(&envelope.delivery.epoch)
    else {
        return false;
    };
    if pending.delivery != envelope.delivery
        || (matches!(
            pending.delivery.payload,
            crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready { .. }
        ) && !pending.ready_commit_granted)
    {
        return false;
    }
    let pending = state
        .pending_output_route_acknowledgements
        .remove(&envelope.delivery.epoch)
        .expect("validated output-route acknowledgement must remain present");
    pending
        .acknowledge_to
        .cast(DeviceManagerMessage::OutputRouteDeliveryAcknowledged(envelope))
        .is_ok()
}

fn prepare_output_route_ready(state: &ZoneManagerState, envelope: ZoneOutputRouteDeliveryEnvelope) -> bool {
    if !state.delivery_envelope_is_current(&envelope) {
        return false;
    }
    let Some(pending) = state
        .pending_output_route_acknowledgements
        .get(&envelope.delivery.epoch)
    else {
        return false;
    };
    pending.delivery == envelope.delivery
        && matches!(
            pending.delivery.payload,
            crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready { .. }
        )
        && pending
            .acknowledge_to
            .cast(DeviceManagerMessage::OutputRouteReadyPrepared(envelope))
            .is_ok()
}

fn grant_output_route_ready(
    state: &mut ZoneManagerState,
    myself: &ActorRef<ZoneManagerMessage>,
    envelope: ZoneOutputRouteDeliveryEnvelope,
    control_authority_revision: u64,
) -> bool {
    if !state.delivery_envelope_is_current(&envelope) {
        return false;
    }
    let Some(pending) = state
        .pending_output_route_acknowledgements
        .get_mut(&envelope.delivery.epoch)
    else {
        return false;
    };
    if pending.delivery != envelope.delivery
        || !matches!(
            pending.delivery.payload,
            crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready { .. }
        )
    {
        return false;
    }
    pending.ready_commit_granted = true;
    state.zones.get(&envelope.delivery.zone_id).is_some_and(|zone| {
        zone.cast(ZoneMessage::OutputRouteReadyCommitGranted {
            envelope,
            acknowledge_to: myself.clone(),
            control_authority_revision,
        })
        .is_ok()
    })
}

fn complete_zone_lifetime_quiescence(
    state: &mut ZoneManagerState,
    termination: ZoneOutputRouteDeliveryTermination,
) -> bool {
    let exact_retiring = state.retiring_zone_lifetimes.get(&termination.zone_lifetime_id) == Some(&termination);
    let safely_already_completed = !exact_retiring
        && state.authorized_zone_lifetimes.get(&termination.zone_id) != Some(&termination.zone_lifetime_id)
        && state
            .current_zone_delivery_owner(&termination.zone_id, termination.zone_lifetime_id)
            .is_none();
    if !exact_retiring && !safely_already_completed {
        return false;
    }
    if exact_retiring {
        state.retiring_zone_lifetimes.remove(&termination.zone_lifetime_id);
    }
    state.device_manager.as_ref().is_some_and(|device_manager| {
        device_manager
            .cast(DeviceManagerMessage::OutputRouteLifetimeRetirementCompleted(
                termination,
            ))
            .is_ok()
    })
}

fn ordinary_added_for_zone(
    added: &[DeviceId],
    fenced_zone_lifetimes: &HashMap<DeviceId, HashSet<ZoneLifetimeId>>,
    zone_lifetime_id: ZoneLifetimeId,
) -> Vec<DeviceId> {
    added
        .iter()
        .filter(|device_id| {
            !fenced_zone_lifetimes
                .get(*device_id)
                .is_some_and(|lifetimes| lifetimes.contains(&zone_lifetime_id))
        })
        .cloned()
        .collect()
}

fn freeze_startup_authority_before_initial_reads() -> Result<(
    CommittedAuthorityBundle,
    crate::music_player::types::AuthorityCommitResult,
)> {
    freeze_startup_authority(None)
}

fn begin_startup_authority_admission(
    zone_configs: &[ZoneConfig],
) -> Result<(
    CommittedAuthorityBundle,
    crate::music_player::types::AuthorityCommitResult,
)> {
    freeze_startup_authority(Some(zone_configs))
}

fn freeze_startup_authority(
    replacement_zone_configs: Option<&[ZoneConfig]>,
) -> Result<(
    CommittedAuthorityBundle,
    crate::music_player::types::AuthorityCommitResult,
)> {
    let db = crate::db::AppDb::get();
    let local_endpoint_id = db.get_auth_identity()?.public_key;
    db.update_committed_control_plane(|zone_configs, previous, snapshots| {
        if let Some(replacement) = replacement_zone_configs {
            *zone_configs = replacement.to_vec();
            zone_configs.sort_by_key(|config| config.sort_order);
        }
        let last_target = previous
            .as_ref()
            .and_then(|bundle| bundle.snapshot.authority.target())
            .cloned()
            .filter(|target| {
                target.host_endpoint_id != local_endpoint_id
                    || zone_configs.iter().any(|config| config.id == target.zone_id)
            });
        let (mut bundle, _) = rebuild_committed_authority_bundle(
            zone_configs,
            previous.as_ref(),
            snapshots,
            AuthorityRebuildPolicy::ResetRuntimeSummaries,
            local_endpoint_id,
            None,
        )?;
        bundle.snapshot.authority = ZoneControlAuthorityState::Frozen { last_target };
        let (bundle, commit) =
            crate::music_player::control_authority::prepare_authority_commit(previous.as_ref(), bundle.snapshot)?;
        *previous = Some(bundle.clone());
        Ok((bundle, commit))
    })
}

fn trace_zone_startup_outcome(
    outcome: &'static str,
    reason: Option<&'static str>,
    stage: Option<&'static str>,
    open_count: Option<usize>,
    closed_count: Option<usize>,
    total_count: Option<usize>,
) {
    tracing::info!(
        event = "zone_startup_outcome",
        outcome,
        reason,
        stage,
        open_count,
        closed_count,
        total_count,
        "zone_startup_outcome"
    );
}

fn zone_startup_closed_reason_code(reason: ZoneStartupClosedReason) -> &'static str {
    match reason {
        ZoneStartupClosedReason::Unavailable => "unavailable",
    }
}

fn select_converged_current_zone(
    previous_current: Option<&ZoneId>,
    terminal_zone_ids: &HashSet<ZoneId>,
) -> Option<ZoneId> {
    previous_current
        .filter(|zone_id| terminal_zone_ids.contains(*zone_id))
        .cloned()
        .or_else(|| {
            terminal_zone_ids
                .contains(DEFAULT_ZONE_ID)
                .then(|| DEFAULT_ZONE_ID.to_string())
        })
}

fn commit_startup_active_authority(
    zone_id: ZoneId,
) -> Result<(
    CommittedAuthorityBundle,
    crate::music_player::types::AuthorityCommitResult,
)> {
    let db = crate::db::AppDb::get();
    let local_endpoint_id = db.get_auth_identity()?.public_key;
    let player = db.get_player_config()?;
    db.update_committed_control_plane(|_, committed_authority_bundle, _| {
        let previous = committed_authority_bundle
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("startup authority admission is missing"))?;
        let mut snapshot = previous.snapshot.clone();
        // An ordinary disconnect retains the remote selection. Older versions
        // could also leave an explicitly departed target selected across restart.
        if !snapshot.authority.target().is_some_and(|target| {
            target.host_endpoint_id != local_endpoint_id && player.pending_zone_leave(target).is_none()
        }) {
            snapshot.authority = ZoneControlAuthorityState::Active {
                target: lianyin_share::structs::zone_control::ZoneTarget {
                    zone_id,
                    host_endpoint_id: local_endpoint_id,
                },
            };
        }
        let (bundle, commit) =
            crate::music_player::control_authority::prepare_authority_commit(Some(previous), snapshot)?;
        *committed_authority_bundle = Some(bundle.clone());
        Ok((bundle, commit))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartupCleanupOutcome {
    Graceful,
    Forced,
    Unresolved,
}

impl StartupCleanupOutcome {
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unresolved, _) | (_, Self::Unresolved) => Self::Unresolved,
            (Self::Forced, _) | (_, Self::Forced) => Self::Forced,
            _ => Self::Graceful,
        }
    }
}

pub(super) async fn cleanup_rejected_zone_child(
    child: ractor::ActorCell,
    abort_fence: &ZoneStartupAbortFence,
    fatal_owner: &ZoneStartupFatalCleanupLatch,
    force_graceful_timeout: bool,
    force_kill_timeout: bool,
) -> StartupCleanupOutcome {
    abort_fence.request_abort();
    abort_fence.wait_drained().await;
    let graceful = if force_graceful_timeout {
        false
    } else {
        child
            .stop_and_wait(Some("startup_registry_sealed".to_string()), Some(STARTUP_STOP_TIMEOUT))
            .await
            .is_ok()
    };
    if graceful || child.get_status() == ActorStatus::Stopped {
        return StartupCleanupOutcome::Graceful;
    }
    let killed = if force_kill_timeout {
        false
    } else {
        child.kill_and_wait(Some(STARTUP_STOP_TIMEOUT)).await.is_ok()
    };
    if killed || child.get_status() == ActorStatus::Stopped {
        return StartupCleanupOutcome::Forced;
    }
    fatal_owner.mark();
    fatal_owner.retain_fatal_zone_child(child);
    StartupCleanupOutcome::Unresolved
}

fn transfer_child_to_supervisor(myself: &ActorRef<ZoneManagerMessage>, child: ractor::ActorCell) -> bool {
    let manager = myself.get_cell();
    let Some(supervisor) = manager.try_get_supervisor() else {
        return false;
    };
    child.unlink(manager);
    child.link(supervisor);
    true
}

async fn stop_startup_attempt(
    state: &mut ZoneManagerState,
    prior_outcome: StartupCleanupOutcome,
) -> StartupCleanupOutcome {
    for fence in state.startup_abort_fences.values() {
        fence.request_abort();
    }
    for fence in state.startup_abort_fences.values() {
        fence.wait_drained().await;
    }

    let mut outcome = prior_outcome;
    for zone in state.zones.values() {
        let cleanup_prepared = if zone.get_status() >= ActorStatus::Stopping {
            true
        } else {
            match tokio::time::timeout(STARTUP_RPC_TIMEOUT, async {
                call!(zone, |reply| ZoneMessage::PrepareDelete { reply })
            })
            .await
            {
                Ok(Ok(Ok(()))) => true,
                Ok(Ok(Err(error))) => {
                    tracing::error!(zone_id = zone.get_name(), %error, "startup abort exact cleanup remained unproven; retaining Zone owner");
                    false
                }
                Ok(Err(error)) => {
                    tracing::error!(zone_id = zone.get_name(), %error, "startup abort cleanup barrier call failed; retaining Zone owner");
                    false
                }
                Err(_) => {
                    tracing::error!(
                        zone_id = zone.get_name(),
                        "startup abort cleanup barrier timed out; retaining Zone owner"
                    );
                    false
                }
            }
        };
        if !cleanup_prepared {
            outcome = StartupCleanupOutcome::Unresolved;
            state.fatal_cleanup_latch.mark();
            state.fatal_cleanup_latch.retain_fatal_zone_child(zone.get_cell());
            continue;
        }

        #[cfg(test)]
        let graceful = if state.force_graceful_stop_timeout {
            false
        } else {
            zone.stop_and_wait(Some("startup_abort".to_string()), Some(STARTUP_STOP_TIMEOUT))
                .await
                .is_ok()
        };
        #[cfg(not(test))]
        let graceful = zone
            .stop_and_wait(Some("startup_abort".to_string()), Some(STARTUP_STOP_TIMEOUT))
            .await
            .is_ok();
        if graceful || zone.get_status() == ActorStatus::Stopped {
            state.fatal_cleanup_latch.unregister_zone_child(zone.get_id());
            continue;
        }

        outcome = outcome.merge(StartupCleanupOutcome::Forced);
        #[cfg(test)]
        if let Some((entered, release)) = state.forced_kill_gate.take() {
            entered.notify_one();
            release.notified().await;
        }
        #[cfg(test)]
        let killed = if state.force_kill_timeout {
            false
        } else {
            zone.kill_and_wait(Some(STARTUP_STOP_TIMEOUT)).await.is_ok()
        };
        #[cfg(not(test))]
        let killed = zone.kill_and_wait(Some(STARTUP_STOP_TIMEOUT)).await.is_ok();
        if !killed && zone.get_status() != ActorStatus::Stopped {
            outcome = StartupCleanupOutcome::Unresolved;
            state.fatal_cleanup_latch.mark();
            state.fatal_cleanup_latch.retain_fatal_zone_child(zone.get_cell());
            continue;
        }
        state.fatal_cleanup_latch.unregister_zone_child(zone.get_id());
    }

    outcome
}

fn transfer_unresolved_startup_children_to_supervisor(
    myself: &ActorRef<ZoneManagerMessage>,
    state: &ZoneManagerState,
) -> bool {
    let manager = myself.get_cell();
    let Some(supervisor) = manager.try_get_supervisor() else {
        return false;
    };
    for zone in state.zones.values() {
        let child = zone.get_cell();
        child.unlink(manager.clone());
        child.link(supervisor.clone());
    }
    true
}

#[ractor::async_trait]
impl Actor for ZoneManager {
    type Msg = ZoneManagerMessage;
    type State = ZoneManagerState;
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::info!("ZoneManager: starting");
        let db = crate::db::AppDb::get();
        let local_endpoint_id = db.get_auth_identity()?.public_key;
        db.migrate_zone_selection_target(local_endpoint_id)?;
        Ok(ZoneManagerState::new(local_endpoint_id))
    }

    #[tracing::instrument(skip_all, name = "zone_manager")]
    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            ZoneManagerMessage::MusicMetadataUpdated(update) => {
                for (zone_id, zone) in &state.zones {
                    if let Err(error) = zone.cast(ZoneMessage::MusicMetadataUpdated(update.clone())) {
                        tracing::warn!(%zone_id, %error, "通知 Zone 资料刷新失败");
                    }
                }
            }
            ZoneManagerMessage::SetDeviceManager { device_manager } => {
                tracing::debug!("ZoneManager: Setting DeviceManager reference");
                state.device_manager = Some(device_manager);
            }

            ZoneManagerMessage::SetEndpointClockRegistry {
                endpoint_clock_registry,
            } => {
                tracing::debug!("ZoneManager: Setting EndpointClockRegistry reference");
                state.endpoint_clock_registry = Some(endpoint_clock_registry);
            }

            ZoneManagerMessage::SetEmitSender { emit_sender } => {
                tracing::debug!("ZoneManager: Setting EmitSender reference");
                state.emit_sender = Some(emit_sender);
            }

            ZoneManagerMessage::SetEndpointServer { endpoint_server } => {
                tracing::debug!("ZoneManager: Setting EndpointServer reference");
                state.endpoint_server = Some(endpoint_server.clone());
                // 广播给所有已存在的 Zone
                for (zone_id, zone_ref) in &state.zones {
                    if let Err(e) = zone_ref.cast(ZoneMessage::SetEndpointServer {
                        endpoint_server: endpoint_server.clone(),
                    }) {
                        tracing::warn!(zone_id, error = %e, "Failed to send SetEndpointServer to zone");
                    }
                }
                state.reconcile_observations(myself.clone(), true).await;
            }

            ZoneManagerMessage::EndpointRevoked { endpoint_id } => {
                tracing::info!(endpoint_id, "ZoneManager: Broadcasting EndpointRevoked to all zones");
                for (zone_id, zone_ref) in &state.zones {
                    if let Err(e) = zone_ref.cast(ZoneMessage::EndpointRevoked {
                        endpoint_id: endpoint_id.clone(),
                    }) {
                        tracing::warn!(zone_id, error = %e, "Failed to send EndpointRevoked to zone");
                    }
                }
                let affected: Vec<_> = state
                    .shared_observations
                    .runs
                    .iter()
                    .filter(|(target, _)| target.host_endpoint_id.to_string() == endpoint_id)
                    .map(|(target, run)| (target.clone(), run.generation))
                    .collect();
                for (target, generation) in affected {
                    state.resume_observation(myself.clone(), target, generation).await;
                }
            }

            ZoneManagerMessage::CreateZone {
                id,
                name,
                device_ids,
                reply,
            } => {
                tracing::info!(zone_name = %name, device_count = device_ids.len(), "Creating zone");
                let zone_id = id.unwrap_or_else(|| Uuid::new_v4().to_string());
                let zone_lifetime_id = ZoneLifetimeId::new();
                let sort_order = state.allocate_sort_order();
                let abort_fence = ZoneStartupAbortFence::default();

                let zone_info = ZoneInfo {
                    output_device_names: Default::default(),
                    id: zone_id.clone(),
                    name: name.clone(),
                    playback_state: PlaybackState::Stopped,
                    current_track: None,
                    volume: 1.0,
                    devices: device_ids.clone(),
                    sort_order,
                };

                match Actor::spawn_linked(
                    Some(format!("zone_{}", zone_id.clone())),
                    Zone,
                    ZoneArguments {
                        zone_id: zone_id.clone(),
                        zone_lifetime_id,
                        name: name.clone(),
                        device_ids: device_ids.clone(),
                        device_manager: state.device_manager.clone(),
                        emit_sender: state.emit_sender.clone(),
                        endpoint_server: state.endpoint_server.clone(),
                        transport_preference: ZoneTransportPreference::Raw,
                        source_preference: Default::default(),
                        endpoint_clock_registry: state.endpoint_clock_registry.clone(),
                        lifecycle_clock: Arc::new(
                            crate::music_player::sync::lifecycle_clock::TokioPreciseLifecycleClock::default(),
                        ),
                        startup_abort_fence: abort_fence.clone(),
                        startup_reconcile_deferred: false,
                    },
                    myself.get_cell(),
                )
                .await
                {
                    Ok((zone_ref, _)) => {
                        if !state.fatal_cleanup_latch.register_zone_child(zone_ref.get_cell()) {
                            let cleanup_outcome = cleanup_rejected_zone_child(
                                zone_ref.get_cell(),
                                &abort_fence,
                                &state.fatal_cleanup_latch,
                                false,
                                false,
                            )
                            .await;
                            if cleanup_outcome == StartupCleanupOutcome::Unresolved {
                                let _ = transfer_child_to_supervisor(&myself, zone_ref.get_cell());
                                drop(reply);
                                myself.stop(Some("late_zone_child_cleanup_unresolved".to_string()));
                                return Ok(());
                            }
                            let _ = reply.send(Err(anyhow::anyhow!("Zone child registry is sealed")));
                            return Ok(());
                        }
                        state.authorize_zone_lifetime(zone_id.clone(), zone_lifetime_id);
                        let Some(_delivery_owner) =
                            state.register_zone_delivery_owner(zone_id.clone(), zone_lifetime_id)
                        else {
                            let _ = reply.send(Err(anyhow::anyhow!("Zone lifetime is permanently sealed")));
                            return Ok(());
                        };
                        state.zones.insert(zone_id.clone(), zone_ref);
                        retry_pending_output_route_failures(state);
                        state.zone_infos.insert(zone_id.clone(), zone_info);
                        #[cfg(test)]
                        if let Some(probe) = &state.startup_zone_probe {
                            let _ = probe.send(state.zones[&zone_id].clone());
                        }
                        tracing::debug!(zone_name = %name, "Zone created");

                        let config = ZoneConfig {
                            mixing: Default::default(),
                            output_levels: Default::default(),
                            output_channels: Default::default(),
                            output_device_names: Default::default(),
                            id: zone_id.clone(),
                            name: name.clone(),
                            device_ids: device_ids.clone(),
                            remote_device_relations: vec![],
                            collaboration: Default::default(),
                            transport_preference: Default::default(),
                            source_preference: Default::default(),
                            volume: 1.0,
                            loop_mode: PlaybackLoopMode::RepeatQueue,
                            playback_position: Default::default(),
                            playback_state: Default::default(),
                            play_cursor: None,
                            workspace_state: None,
                            sort_order,
                            manual_delay_ms: 0.0,
                        };
                        let finalize_result = async {
                            // Read the new owner's coherent state before any topology commit.
                            // Read failures use the same rollback as failed topology finalization.
                            let seed = tokio::time::timeout(STARTUP_RPC_TIMEOUT, async {
                                call!(state.zones[&zone_id], ZoneMessage::GetStartupPlaybackSeed)
                            })
                            .await
                            .map_err(|_| anyhow::anyhow!("created zone initial state read timed out"))??;
                            state
                                .finalize_topology_change(
                                    Some(&seed),
                                    |zone_configs, _, committed_zone_sync_snapshots| {
                                        if let Some(pos) = zone_configs.iter().position(|zone| zone.id == config.id) {
                                            zone_configs[pos] = config.clone();
                                        } else {
                                            zone_configs.push(config.clone());
                                        }
                                        committed_zone_sync_snapshots
                                            .insert(zone_id.clone(), seed.committed_sync.clone());
                                        Ok(())
                                    },
                                )
                                .await?;
                            Ok(zone_id.clone())
                        }
                        .await;

                        if let Err(error) = &finalize_result {
                            tracing::error!(zone_id = %zone_id, error = %error, "Create zone finalize failed, rolling back runtime state");
                            let cleanup_prepared = match state.zones.get(&zone_id) {
                                Some(zone) => match prepare_zone_delete_with_timeout(zone).await {
                                    Ok(()) => true,
                                    Err(cleanup_error) => {
                                        tracing::error!(zone_id = %zone_id, error = %cleanup_error, "Create zone rollback cleanup barrier failed; retaining Zone owner");
                                        if let Err(rollback_error) =
                                            set_zone_delete_suppression_with_timeout(zone, false).await
                                        {
                                            tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore Zone persistence after create rollback cleanup failure");
                                        }
                                        false
                                    }
                                },
                                None => true,
                            };
                            if cleanup_prepared {
                                if let Some(zone) = state.zones.remove(&zone_id) {
                                    zone.stop(Some("create_zone_rollback".to_string()));
                                }
                                state.zone_infos.remove(&zone_id);
                                if let Some(owner) = state.current_zone_delivery_owner(&zone_id, zone_lifetime_id)
                                    && state.seal_zone_delivery_owner(&zone_id, owner)
                                {
                                    terminate_zone_output_route_deliveries(state, zone_id.clone(), owner);
                                }
                                if let Err(delete_error) =
                                    crate::db::AppDb::get().delete_committed_zone_sync_snapshot(zone_id.clone())
                                {
                                    tracing::warn!(zone_id = %zone_id, error = %delete_error, "Failed to rollback committed zone sync snapshot after create finalize failure");
                                }
                            }
                        } else {
                            tracing::info!(zone_name = %name, zone_id = %zone_id, device_count = device_ids.len(), "Zone created");
                        }

                        let _ = reply.send(finalize_result);
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "Failed to spawn Zone");
                        let _ = reply.send(Err(anyhow::anyhow!("failed to spawn Zone: {e}")));
                    }
                }
            }

            ZoneManagerMessage::DeleteZone { zone_id, reply } => {
                tracing::info!(zone_id, "Deleting zone");

                // 禁止删除默认 Zone
                if zone_id == DEFAULT_ZONE_ID {
                    tracing::warn!("Cannot delete default zone");
                    let _ = reply.send(Err(anyhow::anyhow!("Cannot delete default zone")));
                } else {
                    let Some(zone_for_cleanup) = state.zones.get(&zone_id).cloned() else {
                        let _ = reply.send(Err(anyhow::anyhow!("Zone '{}' not found", zone_id)));
                        return Ok(());
                    };
                    if let Err(error) = prepare_zone_delete_with_timeout(&zone_for_cleanup).await {
                        tracing::warn!(zone_id = %zone_id, error = %error, "Zone delete cleanup barrier failed; retaining Zone owner");
                        if let Err(rollback_error) =
                            set_zone_delete_suppression_with_timeout(&zone_for_cleanup, false).await
                        {
                            tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore Zone persistence after delete cleanup barrier failure");
                        }
                        let _ = reply.send(Err(error));
                        return Ok(());
                    }

                    let previous_config = match crate::db::AppDb::get().get_zone_config(zone_id.clone()) {
                        Ok(config) => config,
                        Err(error) => {
                            if let Err(rollback_error) =
                                set_zone_delete_suppression_with_timeout(&zone_for_cleanup, false).await
                            {
                                tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore Zone persistence after delete config snapshot failure");
                            }
                            let _ = reply.send(Err(anyhow::anyhow!(
                                "failed to snapshot Zone config before deleting '{zone_id}': {error}"
                            )));
                            return Ok(());
                        }
                    };
                    let previous_committed_sync_snapshot = match crate::db::AppDb::get()
                        .get_committed_zone_sync_snapshot(zone_id.clone())
                    {
                        Ok(snapshot) => snapshot,
                        Err(error) => {
                            if let Err(rollback_error) =
                                set_zone_delete_suppression_with_timeout(&zone_for_cleanup, false).await
                            {
                                tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore Zone persistence after delete sync snapshot failure");
                            }
                            let _ = reply.send(Err(anyhow::anyhow!(
                                "failed to snapshot committed Zone sync before deleting '{zone_id}': {error}"
                            )));
                            return Ok(());
                        }
                    };
                    if !state.zone_infos.contains_key(&zone_id) {
                        if let Err(rollback_error) =
                            set_zone_delete_suppression_with_timeout(&zone_for_cleanup, false).await
                        {
                            tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore Zone persistence after missing delete metadata");
                        }
                        let _ = reply.send(Err(anyhow::anyhow!("Zone info '{}' not found", zone_id)));
                        return Ok(());
                    }

                    let delivery_owner = state.zone_delivery_owners.get(&zone_id).copied();
                    let zone = match state.zones.remove(&zone_id) {
                        Some(zone) => zone,
                        None => {
                            if let Err(rollback_error) =
                                set_zone_delete_suppression_with_timeout(&zone_for_cleanup, false).await
                            {
                                tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore Zone persistence after missing delete actor");
                            }
                            let _ = reply.send(Err(anyhow::anyhow!("Zone '{}' not found", zone_id)));
                            return Ok(());
                        }
                    };
                    let zone_info = match state.zone_infos.remove(&zone_id) {
                        Some(zone_info) => zone_info,
                        None => {
                            state.zones.insert(zone_id.clone(), zone);
                            if let Err(rollback_error) =
                                set_zone_delete_suppression_with_timeout(&zone_for_cleanup, false).await
                            {
                                tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore Zone persistence after missing delete metadata");
                            }
                            let _ = reply.send(Err(anyhow::anyhow!("Zone info '{}' not found", zone_id)));
                            return Ok(());
                        }
                    };

                    let finalize_result = async {
                        state
                            .finalize_topology_change(None, |zone_configs, _, committed_zone_sync_snapshots| {
                                zone_configs.retain(|zone| zone.id != zone_id);
                                committed_zone_sync_snapshots.remove(&zone_id);
                                Ok(())
                            })
                            .await?;
                        Ok(())
                    }
                    .await;

                    match finalize_result {
                        Ok(()) => {
                            // Topology deletion is already committed. Cleanup
                            // must not enter the failed-delete rollback branch.
                            if let Err(error) = crate::db::AppDb::get().remove_zone_workspace(&zone_id) {
                                tracing::warn!(zone_id = %zone_id, error = %error, "Zone deleted but workspace cleanup failed");
                            }
                            if let Some(owner) = delivery_owner
                                && state.seal_zone_delivery_owner(&zone_id, owner)
                            {
                                terminate_zone_output_route_deliveries(state, zone_id.clone(), owner);
                            }
                            state.startup_abort_fences.remove(&zone_id);
                            zone.stop(Some("deleted".to_string()));
                            let _ = reply.send(Ok(()));
                        }
                        Err(error) => {
                            tracing::error!(zone_id = %zone_id, error = %error, "Delete zone finalize failed, rolling back runtime state");
                            state.zones.insert(zone_id.clone(), zone);
                            let rollback_config = previous_config.clone().unwrap_or(ZoneConfig {
                                mixing: Default::default(),
                                output_levels: Default::default(),
                                output_channels: Default::default(),
                                output_device_names: Default::default(),
                                id: zone_id.clone(),
                                name: zone_info.name.clone(),
                                device_ids: zone_info.devices.clone(),
                                remote_device_relations: vec![],
                                collaboration: Default::default(),
                                transport_preference: Default::default(),
                                source_preference: Default::default(),
                                volume: zone_info.volume,
                                loop_mode: PlaybackLoopMode::RepeatQueue,
                                playback_position: Default::default(),
                                playback_state: zone_info.playback_state,
                                play_cursor: None,
                                workspace_state: None,
                                sort_order: zone_info.sort_order,
                                manual_delay_ms: 0.0,
                            });
                            state.zone_infos.insert(zone_id.clone(), zone_info);
                            if let Some(zone) = state.zones.get(&zone_id).cloned()
                                && let Err(rollback_error) =
                                    set_zone_delete_suppression_with_timeout(&zone, false).await
                            {
                                tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore Zone persistence after delete finalize failure");
                            }
                            if let Err(rollback_error) = crate::db::AppDb::get().save_zone_config(rollback_config) {
                                tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore zone config after delete finalize failure");
                            }
                            if let Some(previous_snapshot) = previous_committed_sync_snapshot {
                                if let Err(rollback_error) =
                                    crate::db::AppDb::get().save_committed_zone_sync_snapshot(&previous_snapshot)
                                {
                                    tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to restore committed zone sync snapshot after delete finalize failure");
                                }
                            } else if let Err(rollback_error) =
                                crate::db::AppDb::get().delete_committed_zone_sync_snapshot(zone_id.clone())
                            {
                                tracing::warn!(zone_id = %zone_id, error = %rollback_error, "Failed to keep committed zone sync snapshot absent after delete finalize failure");
                            }
                            let _ = reply.send(Err(error));
                        }
                    }
                }
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestTopologyFinalizeDelay { delay } => {
                state.topology_finalize_delay = Some(delay);
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestForceAuthorityPersistFailure { enabled } => {
                state.force_authority_persist_failure = enabled;
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestForceStartupFinalizeFailure { enabled } => {
                state.force_startup_finalize_failure = enabled;
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestForceStartupFailureAfterZoneRegistration { enabled } => {
                state.force_startup_failure_after_zone_registration = enabled;
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestStartupZoneProbe { sender } => {
                state.startup_zone_probe = Some(sender);
            }

            ZoneManagerMessage::PublishSharedState { zone_id } => {
                if let Some(zone) = state.zones.get(&zone_id) {
                    if let Err(error) = zone.cast(ZoneMessage::PublishSharedState) {
                        tracing::warn!(%error, "committed Zone membership observation could not reach its owner");
                    }
                }
            }
            ZoneManagerMessage::BeginClientJoin { input, reply } => {
                let db = crate::db::AppDb::get();
                let epoch = match db.zone_peer_relationship_epoch(input.client) {
                    Ok(epoch) => epoch,
                    Err(error) => {
                        let _ = reply.send(Err(error));
                        return Ok(());
                    }
                };
                if let Err(error) = state.retire_client_relationship(input.client, epoch).await {
                    let _ = reply.send(Err(error));
                    return Ok(());
                }
                let zone_id = input.target.zone_id.clone();
                let result = db.begin_zone_join(input);
                if let Ok(request) = &result
                    && request.status == lianyin_share::structs::zone_control::ZoneJoinStatus::Committed
                {
                    if let Some(zone) = state.zones.get(&zone_id) {
                        let _ = zone.cast(ZoneMessage::PublishSharedState);
                    }
                    state.emit_zone_list_changed().await;
                }
                let _ = reply.send(result);
            }
            ZoneManagerMessage::RetireClientRelationship {
                client,
                before_epoch,
                reply,
            } => {
                let _ = reply.send(state.retire_client_relationship(client, before_epoch).await);
            }
            ZoneManagerMessage::DecideClientJoin {
                zone_id,
                request_id,
                caller,
                initial_capabilities,
                accept,
                reply,
            } => {
                let result = crate::db::AppDb::get().decide_zone_join(
                    &zone_id,
                    request_id,
                    caller,
                    initial_capabilities,
                    accept,
                );
                if result.is_ok() {
                    if let Some(zone) = state.zones.get(&zone_id) {
                        let _ = zone.cast(ZoneMessage::PublishSharedState);
                    }
                    state.emit_zone_list_changed().await;
                }
                let _ = reply.send(result);
            }
            ZoneManagerMessage::CancelClientJoin {
                zone_id,
                request_id,
                caller,
                reply,
            } => {
                let _ = reply.send(crate::db::AppDb::get().cancel_zone_join(&zone_id, request_id, caller));
            }
            ZoneManagerMessage::SetClientCapabilities {
                zone_id,
                client,
                membership_id,
                capabilities,
                reply,
            } => {
                let result =
                    crate::db::AppDb::get().set_zone_client_capabilities(&zone_id, client, membership_id, capabilities);
                if result.is_ok() {
                    if let Some(zone) = state.zones.get(&zone_id) {
                        if !capabilities.allows(lianyin_share::structs::permission::Permissions::ZONE_OVERLAY) {
                            let _ = zone.cast(ZoneMessage::RevokeOverlay { client, membership_id });
                        }
                        let _ = zone.cast(ZoneMessage::PublishSharedState);
                    }
                    state.emit_zone_list_changed().await;
                }
                let _ = reply.send(result);
            }
            ZoneManagerMessage::RemoveClientMember {
                zone_id,
                client,
                membership_id,
                reply,
            } => {
                let result = state.remove_client_member(zone_id, client, membership_id).await;
                state.emit_zone_list_changed().await;
                let _ = reply.send(result);
            }

            ZoneManagerMessage::RenameZone { zone_id, name } => {
                tracing::info!(zone_id, name, "Renaming zone");

                // 禁止重命名默认 Zone
                if zone_id == DEFAULT_ZONE_ID {
                    tracing::warn!("Cannot rename default zone");
                } else if let Some(zone_info) = state.zone_infos.get_mut(&zone_id) {
                    zone_info.name = name.clone();

                    // 持久化到数据库
                    if let Ok(Some(mut config)) = crate::db::AppDb::get().get_zone_config(zone_id.clone()) {
                        config.name = name;
                        if let Err(e) = crate::db::AppDb::get().save_zone_runtime_config(config) {
                            tracing::error!(error = %e, "Failed to save zone config after rename");
                        }
                    }

                    if let Some(zone) = state.zones.get(&zone_id) {
                        let _ = zone.cast(ZoneMessage::PublishSharedState);
                    }
                    // 通知前端 zone 列表变化
                    state.emit_zone_list_changed().await;
                } else {
                    tracing::warn!(zone_id, "Zone not found for rename");
                }
            }

            ZoneManagerMessage::ListZones(reply) => {
                let zones = state.sorted_live_zone_infos().await;
                let _ = reply.send(zones);
            }

            ZoneManagerMessage::GetZone { zone_id, reply } => {
                let zone = state.zones.get(&zone_id).cloned();
                let _ = reply.send(zone);
            }

            ZoneManagerMessage::GetZoneInfo { zone_id, reply } => {
                let zone_info = state.build_live_zone_info(&zone_id).await;
                let _ = reply.send(zone_info);
            }

            ZoneManagerMessage::GetZoneInfoSnapshot { zone_id, reply } => {
                let zone_info = state.build_live_zone_info_result(&zone_id).await;
                let _ = reply.send(zone_info);
            }

            ZoneManagerMessage::AddDeviceToZone {
                zone_id,
                device_id,
                reply,
            } => {
                let _ = reply.send(state.add_device_to_zone(zone_id, device_id).await);
            }

            ZoneManagerMessage::ReconcileAttachedDevice {
                zone_id,
                device_id,
                reply,
            } => {
                let _ = reply.send(state.reconcile_attached_device(zone_id, device_id).await);
            }

            ZoneManagerMessage::RemoveDeviceFromZone {
                zone_id,
                device_id,
                reply,
            } => {
                let _ = reply.send(state.remove_device_from_zone(zone_id, device_id).await);
            }

            ZoneManagerMessage::RetireTerminalRemoteRelationFromZone {
                zone_id,
                device_id,
                reply,
            } => {
                let _ = reply.send(
                    state
                        .retire_terminal_remote_relation_from_zone(zone_id, device_id)
                        .await,
                );
            }

            ZoneManagerMessage::SetDeviceDelay {
                zone_id,
                device_id,
                delay_ms,
            } => {
                tracing::info!(device_id, delay_ms, zone_id, "SetDeviceDelay");
                if let Some(zone) = state.zones.get(&zone_id) {
                    let _ = zone.cast(ZoneMessage::SetDeviceDelay { device_id, delay_ms });
                }
            }

            ZoneManagerMessage::LoadZones { device_manager, reply } => {
                if state.load_state != ZoneLoadState::NotStarted {
                    let failure = if state.load_state == ZoneLoadState::CleanupBlocked {
                        ZoneStartupLoadFailure::cleanup_blocked(
                            "admission",
                            anyhow::anyhow!("startup cleanup is blocked for this manager"),
                        )
                    } else {
                        ZoneStartupLoadFailure::retryable(
                            "admission",
                            anyhow::anyhow!("zones have already started loading"),
                        )
                    };
                    let _ = reply.send(Err(failure));
                    return Ok(());
                }
                state.load_state = ZoneLoadState::Loading;
                tracing::info!("Loading zones from database");
                state.device_manager = Some(device_manager.clone());

                macro_rules! finish_startup_failure {
                    ($stage:literal, $error:expr, $prior_outcome:expr) => {{
                        let source = anyhow::Error::from($error);
                        trace_zone_startup_outcome("unconverged", None, Some($stage), None, None, None);
                        match stop_startup_attempt(state, $prior_outcome).await {
                            StartupCleanupOutcome::Graceful => {
                                state.zones.clear();
                                state.zone_infos.clear();
                                state.startup_abort_fences.clear();
                                state.device_manager = None;
                                state.load_state = ZoneLoadState::NotStarted;
                                let _ = reply.send(Err(ZoneStartupLoadFailure::retryable($stage, source)));
                            }
                            StartupCleanupOutcome::Forced => {
                                state.zones.clear();
                                state.zone_infos.clear();
                                state.startup_abort_fences.clear();
                                state.device_manager = None;
                                state.load_state = ZoneLoadState::CleanupBlocked;
                                let _ = reply.send(Err(ZoneStartupLoadFailure::cleanup_blocked($stage, source)));
                            }
                            StartupCleanupOutcome::Unresolved => {
                                state.load_state = ZoneLoadState::CleanupBlocked;
                                state.fatal_cleanup_latch.mark();
                                if !transfer_unresolved_startup_children_to_supervisor(&myself, state) {
                                    tracing::error!(
                                        event = "zone_startup_outcome",
                                        outcome = "unconverged",
                                        stage = "cleanup_owner_transfer",
                                        "Zone startup cleanup could not transfer unresolved children to Supervisor"
                                    );
                                }
                                drop(reply);
                                myself.stop(Some("startup_cleanup_unresolved".to_string()));
                            }
                        }
                        return Ok(());
                    }};
                }
                macro_rules! fail_startup {
                    ($stage:literal, $error:expr) => {{ finish_startup_failure!($stage, $error, StartupCleanupOutcome::Graceful) }};
                }

                if let Err(error) = crate::db::AppDb::get().recover_zone_joins() {
                    fail_startup!("recover_client_joins", error);
                }

                // 从数据库获取所有 ZoneConfig，按 sort_order 排序
                let (_, initial_freeze_commit) = match freeze_startup_authority_before_initial_reads() {
                    Ok(result) => result,
                    Err(error) => fail_startup!("freeze_before_initial_reads", error),
                };
                if initial_freeze_commit.changed
                    && let Some(emit_sender) = &state.emit_sender
                {
                    emit_sender
                        .control_authority_changed(initial_freeze_commit.publication)
                        .await;
                }

                let mut zone_configs: Vec<ZoneConfig> = match crate::db::AppDb::get().get_all_zone_configs() {
                    Ok(configs) => configs,
                    Err(error) => {
                        fail_startup!("read_zone_configs", error);
                    }
                };
                let persisted_zone_configs_were_empty = zone_configs.is_empty();
                zone_configs.sort_by_key(|c| c.sort_order);

                tracing::debug!(
                    count = zone_configs.len(),
                    "Loaded zone configs from database (sorted by sort_order)"
                );

                // 计算 next_sort_order（现有最大值 + 1，至少为 1，因为 0 保留给默认 zone）
                state.next_sort_order = zone_configs
                    .iter()
                    .map(|c| c.sort_order)
                    .max()
                    .map(|m| m + 1)
                    .unwrap_or(1)
                    .max(1);

                // 获取可用设备列表（用于过滤非默认 zone 的设备）
                // ===== 确保默认 Zone 存在 =====
                let has_default_zone = zone_configs.iter().any(|c| c.id == DEFAULT_ZONE_ID);

                if has_default_zone {
                    // 从数据库配置中加载默认 zone，但确保它绑定 DEFAULT_DEVICE_ID
                    let default_config_idx = zone_configs.iter().position(|c| c.id == DEFAULT_ZONE_ID).unwrap();
                    let default_config = &mut zone_configs[default_config_idx];
                    // 强制默认 zone 的名字和设备绑定
                    default_config.name = DEFAULT_ZONE_NAME.to_string();
                    default_config.device_ids = vec![DEFAULT_DEVICE_ID.to_string()];
                    default_config.sort_order = 0;
                } else {
                    // 创建默认 zone 配置
                    let default_config = ZoneConfig {
                        mixing: Default::default(),
                        output_levels: Default::default(),
                        output_channels: Default::default(),
                        output_device_names: Default::default(),
                        id: DEFAULT_ZONE_ID.to_string(),
                        name: DEFAULT_ZONE_NAME.to_string(),
                        device_ids: vec![DEFAULT_DEVICE_ID.to_string()],
                        remote_device_relations: vec![],
                        collaboration: Default::default(),
                        transport_preference: Default::default(),
                        source_preference: Default::default(),
                        volume: 1.0,
                        loop_mode: PlaybackLoopMode::RepeatQueue,
                        playback_position: Default::default(),
                        playback_state: Default::default(),
                        play_cursor: None,
                        workspace_state: None,
                        sort_order: 0,
                        manual_delay_ms: 0.0,
                    };
                    zone_configs.insert(0, default_config);
                }

                let repaired_zone_ids = repair_illegal_android_default_bindings(&mut zone_configs);
                #[cfg(test)]
                if state.force_authority_persist_failure {
                    fail_startup!(
                        "begin_authority_admission",
                        anyhow::anyhow!("forced authority persist failure for startup restore")
                    );
                }
                let (restored_authority_bundle, startup_authority_commit) =
                    match begin_startup_authority_admission(&zone_configs) {
                        Ok(result) => result,
                        Err(error) => {
                            tracing::error!(
                                error = %error,
                                "Failed to persist repaired Zone configs and reset runtime authority before restore"
                            );
                            fail_startup!("begin_authority_admission", error);
                        }
                    };
                if startup_authority_commit.changed
                    && let Some(emit_sender) = &state.emit_sender
                {
                    emit_sender
                        .control_authority_changed(startup_authority_commit.publication)
                        .await;
                }
                emit_repaired_default_binding_warnings(state, &zone_configs, &repaired_zone_ids).await;

                let available_devices: Vec<AudioDeviceInfo> = match tokio::time::timeout(STARTUP_RPC_TIMEOUT, async {
                    call!(device_manager, DeviceManagerMessage::ListDevices)
                })
                .await
                {
                    Ok(Ok(devices)) => devices,
                    Ok(Err(error)) => fail_startup!("device_manager_initial_read", anyhow::Error::from(error)),
                    Err(_) => fail_startup!(
                        "device_manager_initial_read_timeout",
                        anyhow::anyhow!("DeviceManager initial read timed out")
                    ),
                };
                let available_device_ids: std::collections::HashSet<String> =
                    available_devices.iter().map(|d| d.id.clone()).collect();
                tracing::debug!(count = available_device_ids.len(), "Found available devices");

                let previous_current = restored_authority_bundle
                    .snapshot
                    .authority
                    .local_zone_id(state.local_endpoint_id)
                    .cloned();
                let mut outcomes = HashMap::<ZoneId, ZoneStartupReconcileOutcome>::new();

                // 加载所有 Zone（按 sort_order 顺序）
                for config in zone_configs.iter_mut() {
                    let is_default_zone = config.id == DEFAULT_ZONE_ID;

                    let configured_devices = config.member_device_ids();
                    if !is_default_zone
                        && !configured_devices
                            .iter()
                            .any(|id| id == DEFAULT_DEVICE_ID || available_device_ids.contains(id))
                        && let Some(emit) = &state.emit_sender
                    {
                        emit.warning(lianyin_share::structs::emit::WarningMsg {
                            i18n_key: "zone-devices-unavailable".to_string(),
                            args: HashMap::from([("zone".to_string(), config.name.clone())]),
                        })
                        .await;
                    }

                    let zone_info = ZoneInfo {
                        output_device_names: Default::default(),
                        id: config.id.clone(),
                        name: config.name.clone(),
                        playback_state: normalized_restored_playback_state(config.playback_state),
                        current_track: None,
                        volume: config.volume,
                        devices: configured_devices.clone(),
                        sort_order: config.sort_order,
                    };

                    let zone_lifetime_id = ZoneLifetimeId::new();
                    let abort_fence = ZoneStartupAbortFence::default();
                    let mut spawn_zone = Box::pin(Actor::spawn_linked(
                        Some(format!("zone_{}", config.id)),
                        Zone,
                        ZoneArguments {
                            zone_id: config.id.clone(),
                            zone_lifetime_id,
                            name: config.name.clone(),
                            device_ids: configured_devices.clone(),
                            device_manager: state.device_manager.clone(),
                            emit_sender: state.emit_sender.clone(),
                            endpoint_server: state.endpoint_server.clone(),
                            transport_preference: config.transport_preference,
                            source_preference: config.source_preference,
                            endpoint_clock_registry: state.endpoint_clock_registry.clone(),
                            lifecycle_clock: Arc::new(
                                crate::music_player::sync::lifecycle_clock::TokioPreciseLifecycleClock::default(),
                            ),
                            startup_abort_fence: abort_fence.clone(),
                            startup_reconcile_deferred: true,
                        },
                        myself.get_cell(),
                    ));
                    match tokio::time::timeout(STARTUP_RPC_TIMEOUT, spawn_zone.as_mut()).await {
                        Ok(Ok((zone_ref, _))) => {
                            if !state.fatal_cleanup_latch.register_zone_child(zone_ref.get_cell()) {
                                let cleanup_outcome = cleanup_rejected_zone_child(
                                    zone_ref.get_cell(),
                                    &abort_fence,
                                    &state.fatal_cleanup_latch,
                                    false,
                                    false,
                                )
                                .await;
                                if cleanup_outcome == StartupCleanupOutcome::Unresolved {
                                    let _ = transfer_child_to_supervisor(&myself, zone_ref.get_cell());
                                    state.load_state = ZoneLoadState::CleanupBlocked;
                                    drop(reply);
                                    myself.stop(Some("late_zone_child_cleanup_unresolved".to_string()));
                                    return Ok(());
                                }
                                finish_startup_failure!(
                                    "register_zone_child",
                                    anyhow::anyhow!("Zone child registry is sealed"),
                                    cleanup_outcome
                                );
                            }
                            state
                                .startup_abort_fences
                                .insert(config.id.clone(), abort_fence.clone());
                            state.authorize_zone_lifetime(config.id.clone(), zone_lifetime_id);
                            let Some(_delivery_owner) =
                                state.register_zone_delivery_owner(config.id.clone(), zone_lifetime_id)
                            else {
                                finish_startup_failure!(
                                    "register_zone_delivery_owner",
                                    anyhow::anyhow!("Zone lifetime is permanently sealed"),
                                    StartupCleanupOutcome::Graceful
                                );
                            };
                            state.zones.insert(config.id.clone(), zone_ref.clone());
                            retry_pending_output_route_failures(state);
                            state.zone_infos.insert(config.id.clone(), zone_info.clone());
                            #[cfg(test)]
                            if state.force_startup_failure_after_zone_registration {
                                fail_startup!(
                                    "registered_zone_cleanup",
                                    anyhow::anyhow!("forced startup failure after Zone registration")
                                );
                            }
                            let restore_music_list_id = match select_playback_restore_queue(config) {
                                Ok(music_list_id) => music_list_id,
                                Err(error) => {
                                    fail_startup!("read_workspace_restore_queue", error);
                                }
                            };
                            let restore_input = if let Some(music_list_id) = restore_music_list_id {
                                let music_list = match crate::db::AppDb::get().get_music_list(&music_list_id) {
                                    Ok(music_list) => music_list,
                                    Err(error) => {
                                        fail_startup!("read_restore_queue", error);
                                    }
                                };
                                let persisted_queue_playback_state =
                                    match crate::db::AppDb::get().get_queue_playback_state(&music_list_id) {
                                        Ok(playback_state) => playback_state,
                                        Err(error) => {
                                            fail_startup!("read_queue_playback_state", error);
                                        }
                                    };
                                let play_cursor = restore_play_cursor(
                                    persisted_queue_playback_state.as_ref(),
                                    config.play_cursor.as_ref(),
                                );
                                let (playback_hint, position) = restore_playback_progress(
                                    play_cursor.as_ref(),
                                    config.play_cursor.as_ref(),
                                    config.playback_position.as_ref(),
                                    config.playback_state,
                                );
                                let playback_order_mode = persisted_queue_playback_state
                                    .as_ref()
                                    .map(|state| state.order_mode)
                                    .unwrap_or_default();
                                ZoneStartupRestoreInput {
                                    music_list,
                                    play_cursor,
                                    loop_mode: config.loop_mode,
                                    playback_order_mode,
                                    playback_hint,
                                    volume: config.volume,
                                    position,
                                }
                            } else {
                                ZoneStartupRestoreInput {
                                    music_list: None,
                                    play_cursor: config.play_cursor.clone(),
                                    loop_mode: config.loop_mode,
                                    playback_order_mode: Default::default(),
                                    playback_hint: PlaybackState::Stopped,
                                    volume: config.volume,
                                    position: None,
                                }
                            };
                            match tokio::time::timeout(STARTUP_RPC_TIMEOUT, async {
                                call!(zone_ref, |reply| ZoneMessage::ReconcileStartup {
                                    input: restore_input,
                                    reply,
                                })
                            })
                            .await
                            {
                                Ok(Ok(Ok(outcome))) => {
                                    retry_pending_output_route_failures(state);
                                    if let crate::music_player::types::ZoneStartupDisposition::Closed { reason } =
                                        outcome.disposition
                                    {
                                        trace_zone_startup_outcome(
                                            "closed",
                                            Some(zone_startup_closed_reason_code(reason)),
                                            None,
                                            None,
                                            None,
                                            None,
                                        );
                                    }
                                    outcomes.insert(config.id.clone(), outcome);
                                    #[cfg(test)]
                                    if let Some(probe) = &state.startup_zone_probe {
                                        let _ = probe.send(zone_ref.clone());
                                    }
                                }
                                Ok(Ok(Err(error))) => {
                                    fail_startup!("owner_reconciliation", error);
                                }
                                Ok(Err(error)) => {
                                    fail_startup!("owner_reconciliation_rpc", anyhow::Error::from(error));
                                }
                                Err(_) => fail_startup!(
                                    "owner_reconciliation_timeout",
                                    anyhow::anyhow!("Zone owner reconciliation timed out")
                                ),
                            }
                            tracing::debug!(
                                recovery_stage = "zone_restore",
                                action = "restore_zone_loaded",
                                zone_name = %config.name,
                                device_count = configured_devices.len(),
                                sort_order = config.sort_order,
                                "Loaded zone"
                            );
                        }
                        Ok(Err(e)) => {
                            fail_startup!("spawn_zone", anyhow::Error::from(e));
                        }
                        Err(_) => {
                            #[cfg(test)]
                            let raced_spawn = if let Some((entered, release)) = state.spawn_timeout_race_gate.take() {
                                entered.notify_one();
                                let result = spawn_zone.as_mut().await;
                                release.notified().await;
                                Some(result)
                            } else {
                                None
                            };
                            #[cfg(not(test))]
                            let raced_spawn = None;
                            abort_fence.request_abort();
                            #[cfg(test)]
                            let force_cleanup_budget_timeout = state.force_spawn_cleanup_budget_timeout;
                            #[cfg(not(test))]
                            let force_cleanup_budget_timeout = false;
                            let cancelled_spawn = if let Some(result) = raced_spawn {
                                Some(result)
                            } else if force_cleanup_budget_timeout {
                                None
                            } else {
                                tokio::time::timeout(STARTUP_STOP_TIMEOUT, spawn_zone.as_mut())
                                    .await
                                    .ok()
                            };
                            let Some(cancelled_spawn) = cancelled_spawn else {
                                state.load_state = ZoneLoadState::CleanupBlocked;
                                state.fatal_cleanup_latch.mark();
                                let fatal_owner = state.fatal_cleanup_latch.clone();
                                let task_fatal_owner = fatal_owner.clone();
                                let task_abort_fence = abort_fence.clone();
                                #[cfg(test)]
                                let owner_gate = state.pending_spawn_cleanup_gate.take();
                                let cleanup_handle = tokio::spawn(async move {
                                    #[cfg(test)]
                                    if let Some((entered, release)) = owner_gate {
                                        entered.notify_one();
                                        release.notified().await;
                                    }
                                    if let Ok((zone_ref, _)) = spawn_zone.await {
                                        let _ = cleanup_rejected_zone_child(
                                            zone_ref.get_cell(),
                                            &task_abort_fence,
                                            &task_fatal_owner,
                                            false,
                                            false,
                                        )
                                        .await;
                                    }
                                });
                                let cleanup_owner_id = fatal_owner.track_pending_spawn_cleanup(cleanup_handle);
                                tracing::error!(
                                    cleanup_owner_id,
                                    "Zone startup transferred a pending spawn cleanup owner"
                                );
                                drop(reply);
                                myself.stop(Some("startup_spawn_cleanup_unresolved".to_string()));
                                return Ok(());
                            };
                            if let Ok((zone_ref, _)) = cancelled_spawn {
                                #[cfg(test)]
                                let force_graceful_timeout = state.force_graceful_stop_timeout;
                                #[cfg(not(test))]
                                let force_graceful_timeout = false;
                                #[cfg(test)]
                                let force_kill_timeout = state.force_kill_timeout;
                                #[cfg(not(test))]
                                let force_kill_timeout = false;
                                let cleanup_outcome = cleanup_rejected_zone_child(
                                    zone_ref.get_cell(),
                                    &abort_fence,
                                    &state.fatal_cleanup_latch,
                                    force_graceful_timeout,
                                    force_kill_timeout,
                                )
                                .await;
                                if cleanup_outcome == StartupCleanupOutcome::Unresolved {
                                    let _ = transfer_child_to_supervisor(&myself, zone_ref.get_cell());
                                }
                                finish_startup_failure!(
                                    "spawn_zone_timeout",
                                    anyhow::anyhow!("Zone spawn timed out before pre_start completed"),
                                    cleanup_outcome
                                );
                            }
                            fail_startup!(
                                "spawn_zone_timeout",
                                anyhow::anyhow!("Zone spawn timed out before pre_start completed")
                            );
                        }
                    }
                }

                let terminal_zone_ids = outcomes.keys().cloned().collect::<HashSet<_>>();
                let Some(selected_current) =
                    select_converged_current_zone(previous_current.as_ref(), &terminal_zone_ids)
                else {
                    fail_startup!(
                        "select_current_zone",
                        anyhow::anyhow!("neither persisted current nor converged default is available")
                    );
                };
                #[cfg(test)]
                if state.force_startup_finalize_failure {
                    fail_startup!(
                        "commit_active_authority",
                        anyhow::anyhow!("forced startup active authority failure")
                    );
                }
                let (_active_bundle, active_commit) = match commit_startup_active_authority(selected_current.clone()) {
                    Ok(result) => result,
                    Err(error) => fail_startup!("commit_active_authority", error),
                };
                if active_commit.changed
                    && let Some(emit_sender) = &state.emit_sender
                {
                    emit_sender.control_authority_changed(active_commit.publication).await;
                }

                tracing::info!(
                    recovery_stage = "zone_restore",
                    action = "complete",
                    total_zones = state.zones.len(),
                    current_zone = %selected_current,
                    "Initialization complete"
                );

                // 通知前端 zone 列表
                state.emit_zone_list_changed().await;
                state.load_state = ZoneLoadState::Loaded;
                let open_count = outcomes
                    .values()
                    .filter(|outcome| {
                        matches!(
                            outcome.disposition,
                            crate::music_player::types::ZoneStartupDisposition::Open
                        )
                    })
                    .count();
                let closed_count = outcomes.len().saturating_sub(open_count);
                if persisted_zone_configs_were_empty {
                    trace_zone_startup_outcome(
                        "empty_degradation",
                        None,
                        Some("default_zone_created"),
                        None,
                        None,
                        None,
                    );
                }
                trace_zone_startup_outcome(
                    "ready",
                    None,
                    None,
                    Some(open_count),
                    Some(closed_count),
                    Some(outcomes.len()),
                );
                let _ = reply.send(Ok(()));
            }

            ZoneManagerMessage::GetStartupFatalCleanupLatch(reply) => {
                let _ = reply.send(state.fatal_cleanup_latch.clone());
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestStartupCleanupBehavior {
                force_graceful_timeout,
                force_kill_timeout,
            } => {
                state.force_graceful_stop_timeout = force_graceful_timeout;
                state.force_kill_timeout = force_kill_timeout;
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestStartupForcedKillGate { entered, release } => {
                state.forced_kill_gate = Some((entered, release));
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestStartupSpawnTimeoutRaceGate { entered, release } => {
                state.spawn_timeout_race_gate = Some((entered, release));
            }

            #[cfg(test)]
            ZoneManagerMessage::SetTestStartupPendingSpawnCleanup {
                force_cleanup_budget_timeout,
                owner_entered,
                owner_release,
            } => {
                state.force_spawn_cleanup_budget_timeout = force_cleanup_budget_timeout;
                state.pending_spawn_cleanup_gate = Some((owner_entered, owner_release));
            }

            ZoneManagerMessage::SetZoneViewInterests { mut interests, reply } => {
                if interests.generation > state.shared_observations.views.generation {
                    interests.normalize();
                    state.shared_observations.views = interests;
                    state.reconcile_observations(myself.clone(), false).await;
                }
                let _ = reply.send(());
            }
            ZoneManagerMessage::RefreshSelectedSharedBaseline {
                target,
                expected_control_authority_revision,
                reply,
            } => {
                state.begin_selected_shared_baseline(
                    myself.clone(),
                    target,
                    expected_control_authority_revision,
                    reply,
                );
            }
            ZoneManagerMessage::CompleteSelectedSharedBaseline { context, result, reply } => {
                let _ = reply.send(state.complete_selected_shared_baseline(context, result).await);
            }
            ZoneManagerMessage::RefreshSelectedSharedObservation { reply } => {
                state.reconcile_observations(myself.clone(), false).await;
                let _ = reply.send(());
            }
            ZoneManagerMessage::RetainInputCover { target, hash, reply } => {
                // Download and observation share the same lifetime, even on a late response.
                let cover = state
                    .shared_observations
                    .runs
                    .get_mut(&target)
                    .filter(|run| {
                        run.available
                            && run
                                .last_snapshot
                                .as_ref()
                                .is_some_and(|s| s.player.cover_hash.as_ref() == Some(&hash))
                    })
                    .and_then(|run| {
                        if run.input_cover.is_none() {
                            run.input_cover = Some(std::sync::Arc::new(
                                crate::local_audio_http::temporary_input_cover(&hash).ok()?,
                            ));
                        }
                        run.input_cover.clone()
                    });
                let _ = reply.send(cover);
            }
            ZoneManagerMessage::GetSharedSnapshot { target, reply } => {
                let snapshot = state
                    .shared_observations
                    .runs
                    .get(&target)
                    .filter(|run| run.available)
                    .and_then(|run| run.last_snapshot.clone());
                let _ = reply.send(snapshot);
            }
            ZoneManagerMessage::AdoptSharedSnapshot {
                target,
                generation,
                snapshot,
                reply,
            } => {
                let _ = reply.send(state.adopt_shared_snapshot(target, generation, *snapshot).await);
            }
            ZoneManagerMessage::SharedObservationUnavailable {
                target,
                generation,
                error,
            } => {
                state.observation_unavailable(target, generation, error).await;
            }
            ZoneManagerMessage::ResumeSharedObservation { target, generation } => {
                state.resume_observation(myself.clone(), target, generation).await;
            }
            ZoneManagerMessage::SelectControlTarget { target, reply } => {
                let result = if target.host_endpoint_id == state.local_endpoint_id
                    && !state.zones.contains_key(&target.zone_id)
                {
                    Err(lianyin_share::structs::zone_control::ZoneAccessError::ZoneGone.into())
                } else {
                    crate::db::AppDb::get().select_zone_target(state.local_endpoint_id, target)
                };
                // Explicitly reselecting the same target also repairs consumers
                // from the existing committed baseline without a new revision.
                if let Ok(commit) = &result
                    && let Some(sender) = &state.emit_sender
                {
                    sender.control_authority_changed(commit.publication.clone()).await;
                }
                if result.is_ok() {
                    state.reconcile_observations(myself.clone(), false).await;
                }
                let _ = reply.send(result);
            }

            ZoneManagerMessage::GetCurrentZone(reply) => {
                let current = crate::db::AppDb::get()
                    .get_committed_authority_bundle()
                    .and_then(|bundle| {
                        bundle
                            .and_then(|bundle| {
                                bundle
                                    .snapshot
                                    .authority
                                    .local_zone_id(state.local_endpoint_id)
                                    .cloned()
                            })
                            .ok_or_else(|| anyhow::anyhow!("selected control target is remote or unavailable"))
                    });
                let _ = reply.send(current);
            }

            ZoneManagerMessage::GetCurrentZoneSnapshot(reply) => {
                let zone_info = state.build_current_zone_snapshot().await;
                let _ = reply.send(zone_info);
            }

            ZoneManagerMessage::SaveConfig => {
                tracing::info!("Saving all configuration to database");

                for (zone_id, zone_info) in state.zone_infos.iter() {
                    let snapshot = if let Some(zone_ref) = state.zones.get(zone_id).cloned() {
                        call!(zone_ref, ZoneMessage::GetPlayerStateSnapshot).ok()
                    } else {
                        None
                    };
                    let config = ZoneConfig {
                        mixing: Default::default(),
                        output_levels: Default::default(),
                        output_channels: Default::default(),
                        output_device_names: Default::default(),
                        id: zone_id.clone(),
                        name: zone_info.name.clone(),
                        device_ids: zone_info.devices.clone(),
                        remote_device_relations: vec![],
                        collaboration: Default::default(),
                        transport_preference: Default::default(),
                        source_preference: Default::default(),
                        volume: snapshot
                            .as_ref()
                            .and_then(|state| state.volume)
                            .unwrap_or(zone_info.volume),
                        loop_mode: snapshot
                            .as_ref()
                            .and_then(|state| state.loop_mode)
                            .unwrap_or(PlaybackLoopMode::RepeatQueue),
                        playback_position: snapshot.as_ref().and_then(|state| state.playback_position.clone()),
                        playback_state: snapshot
                            .as_ref()
                            .and_then(|state| state.playback_state)
                            .unwrap_or(zone_info.playback_state),
                        play_cursor: snapshot.as_ref().and_then(|state| state.play_cursor.clone()),
                        workspace_state: None,
                        sort_order: zone_info.sort_order,
                        manual_delay_ms: 0.0,
                    };
                    if let Err(e) = crate::db::AppDb::get().save_zone_runtime_config(config) {
                        tracing::error!(zone_name = %zone_info.name, error = %e, "Failed to save zone config");
                    }
                }
            }
            ZoneManagerMessage::RemoteProxyDetached { actor_id } => {
                for zone in state.zones.values() {
                    let _ = zone.cast(ZoneMessage::RemoteProxyDetached { actor_id });
                }
            }
            ZoneManagerMessage::RemoteSessionReleased { actor_id } => {
                // Membership may already have been removed; old resource owners still need the fact.
                for zone in state.zones.values() {
                    let _ = zone.cast(ZoneMessage::RemoteSessionReleased { actor_id });
                }
            }
            ZoneManagerMessage::RemoteBindingsRecovered { bindings } => {
                // Cleanup can outlive configured membership; the exact output
                // owner decides whether this fact still applies to its resources.
                for zone in state.zones.values() {
                    for (device_id, actor_id) in &bindings {
                        let _ = zone.cast(ZoneMessage::RemoteBindingRecovered {
                            device_id: device_id.clone(),
                            actor_id: *actor_id,
                        });
                    }
                }
            }
            ZoneManagerMessage::DevicesUpdated {
                removed,
                added,
                fenced_zone_lifetimes,
            } => {
                tracing::info!(
                    removed_count = removed.len(),
                    added_count = added.len(),
                    "收到设备变更通知"
                );
                let control_authority_revision = crate::db::AppDb::get()
                    .get_committed_authority_bundle()
                    .ok()
                    .flatten()
                    .map(|bundle| bundle.snapshot.control_authority_revision)
                    .unwrap_or(0);
                let removed_ids: std::collections::HashSet<&DeviceId> = removed.iter().map(|(id, _)| id).collect();
                // 转发到受影响的 Zone：
                // - 受影响定义：(removed ∩ zone.devices) ≠ ∅ 或 (added ∩ zone.devices) ≠ ∅
                //   其中 `__default__` 亦准此（Zone.devices 包含 `__default__` 时）。
                for (zone_id, zone_ref) in &state.zones {
                    if let Some(zone_info) = state.zone_infos.get(zone_id) {
                        let zone_added = state.zone_delivery_owners.get(zone_id).map_or_else(Vec::new, |owner| {
                            ordinary_added_for_zone(&added, &fenced_zone_lifetimes, owner.zone_lifetime_id)
                        });
                        let zone_added_ids: std::collections::HashSet<&DeviceId> = zone_added.iter().collect();
                        let has_removed = zone_info.devices.iter().any(|d| removed_ids.contains(d));
                        let has_added = zone_info.devices.iter().any(|d| zone_added_ids.contains(d));
                        if has_removed || has_added {
                            tracing::info!(zone_name = %zone_info.name, zone_id, "通知 Zone 设备变更");
                            if let Err(cast_error) = zone_ref.cast(ZoneMessage::DevicesUpdated {
                                removed: removed.clone(),
                                added: zone_added,
                                control_authority_revision,
                            }) {
                                tracing::error!(zone_name = %zone_info.name, zone_id, error = %cast_error, "转发设备变更到 Zone 失败");
                            }
                        }
                    }
                }
            }
            ZoneManagerMessage::DeliverOutputRoute {
                delivery,
                acknowledge_to,
            } => {
                let control_authority_revision = crate::db::AppDb::get()
                    .get_committed_authority_bundle()
                    .ok()
                    .flatten()
                    .map(|bundle| bundle.snapshot.control_authority_revision)
                    .unwrap_or(0);
                if !forward_output_route_delivery(state, &myself, delivery, acknowledge_to, control_authority_revision)
                {
                    tracing::warn!("exact output-route delivery retained for retry");
                }
            }
            ZoneManagerMessage::OutputRouteDeliveryConsumed(envelope) => {
                if !consume_output_route_delivery(state, envelope) {
                    tracing::warn!("stale or wrong Zone output-route acknowledgement ignored");
                }
            }
            ZoneManagerMessage::OutputRouteReadyPrepared(envelope) => {
                if !prepare_output_route_ready(state, envelope) {
                    tracing::warn!("stale or wrong Zone Ready preparation ignored");
                }
            }
            ZoneManagerMessage::OutputRouteReadyCommitGranted(envelope) => {
                let control_authority_revision = crate::db::AppDb::get()
                    .get_committed_authority_bundle()
                    .ok()
                    .flatten()
                    .map(|bundle| bundle.snapshot.control_authority_revision)
                    .unwrap_or(0);
                if !grant_output_route_ready(state, &myself, envelope, control_authority_revision) {
                    tracing::warn!("stale or wrong DeviceManager Ready grant ignored");
                }
            }
            ZoneManagerMessage::ZoneOutputRouteLifetimeQuiesced(termination) => {
                if !complete_zone_lifetime_quiescence(state, termination) {
                    tracing::warn!("stale output route lifetime quiescence ignored");
                }
            }
        }
        Ok(())
    }

    async fn handle_supervisor_evt(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: ractor::SupervisionEvent,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match &message {
            ractor::SupervisionEvent::ActorStarted(actor) => {
                tracing::trace!("ZoneManager: child actor started - {:?}", actor.get_name());
            }
            ractor::SupervisionEvent::ActorTerminated(actor, _, reason) => {
                state.fatal_cleanup_latch.unregister_zone_child(actor.get_id());
                tracing::info!(actor = ?actor.get_name(), ?reason, "Child actor terminated");
            }
            ractor::SupervisionEvent::ActorFailed(actor, err) => {
                tracing::error!(actor = ?actor.get_name(), error = %err, "Child actor failed");
            }
            ractor::SupervisionEvent::ProcessGroupChanged(_) => {}
        }
        Ok(())
    }

    async fn post_stop(&self, _myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        tracing::info!("ZoneManager stopping...");
        // PlayerConfig.current_zone_id removed (Task 3 cutover), nothing to save.
        state.shared_observations.runs.clear();
        tracing::info!("ZoneManager stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests;
