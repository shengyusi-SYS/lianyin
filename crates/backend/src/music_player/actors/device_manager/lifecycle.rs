//! 本机输出设备的创建、刷新和生命周期管理。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lianyin_share::structs::player_state::DEFAULT_DEVICE_ID;
use lianyin_share::structs::player_state::DeviceOccupancy;
use ractor::{Actor, ActorRef};

use crate::music_player::types::{
    AudioDeviceInfo, DeviceId, DeviceLostReason, DeviceManagerMessage, DeviceUser, LocalDeviceMessage, ZoneId,
    ZoneManagerMessage,
};

use super::super::local_device::{LocalDevice, LocalDeviceArguments};
use super::{
    DefaultRouteAdmission, DeviceManager, DeviceManagerState, DeviceRefreshTrigger, REMOTE_DEVICE_PREFIX,
    enumerate::{
        DefaultRoutePolicy, EnumeratedDefaultOutput, default_route_policy, enumerate_default_output,
        enumerate_physical_devices,
    },
};

impl DeviceManager {
    pub(super) fn shared_default_instance(state: &DeviceManagerState) -> Option<String> {
        (state.default_route_admission == DefaultRouteAdmission::Ready
            && state.local_audio_session.is_some_and(|session| session.available))
        .then(|| state.default_projection_instance_id.clone())
        .flatten()
    }

    pub(super) async fn report_local_session_observation(
        state: &mut DeviceManagerState,
        manager: &ActorRef<DeviceManagerMessage>,
        observation: lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke,
    ) {
        if state
            .local_audio_session
            .is_none_or(|current| observation.revision > current.revision)
        {
            let changed = state
                .local_audio_session
                .is_none_or(|current| current.available != observation.available);
            state.local_audio_session = Some(observation);
            let supersedes_preparation = state.default_activation.as_ref().is_some_and(|pending| {
                !observation.available || pending.revision.checked_add(1) != Some(observation.revision)
            });
            if supersedes_preparation && let Some(pending) = state.default_activation.take() {
                for reply in pending.replies {
                    let _ = reply.send(None);
                }
            }
            if changed {
                Self::refresh_devices(state, manager, DeviceRefreshTrigger::AudioSessionChanged).await;
            }
        }
    }

    pub(super) async fn prepare_shared_default_output(
        state: &mut DeviceManagerState,
        manager: &ActorRef<DeviceManagerMessage>,
        reply: ractor::RpcReplyPort<Option<String>>,
    ) {
        if let Some(instance) = Self::shared_default_instance(state) {
            let _ = reply.send(Some(instance));
            return;
        }
        let Some(session) = state.local_audio_session else {
            let _ = reply.send(None);
            return;
        };
        if let Some(pending) = &mut state.default_activation {
            if pending.revision == session.revision
                || (session.available && pending.revision.checked_add(1) == Some(session.revision))
            {
                pending.replies.retain(|reply| !reply.is_closed());
                pending.replies.push(reply);
                return;
            }
        }
        if session.available {
            Self::refresh_devices(state, manager, DeviceRefreshTrigger::Poll).await;
            let _ = reply.send(Self::shared_default_instance(state));
            return;
        }

        #[cfg(test)]
        let test_activate = state.test_default_activation.clone();
        let revision = session.revision;
        state.default_activation = Some(super::SharedDefaultActivation {
            revision,
            replies: vec![reply],
        });
        let manager = manager.clone();
        tokio::spawn(async move {
            let observation = tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                if let Some(activate) = test_activate {
                    return activate(revision);
                }
                #[cfg(target_os = "ios")]
                {
                    match lianyin_media::ios::try_restore(revision) {
                        Ok(availability) => Some(lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke {
                            revision: availability.revision,
                            available: availability.available,
                        }),
                        Err(error) => {
                            tracing::debug!(%error, revision, "explicit remote default activation unavailable");
                            None
                        }
                    }
                }
                #[cfg(not(target_os = "ios"))]
                None
            })
            .await
            .ok()
            .flatten();
            let _ = manager.cast(DeviceManagerMessage::SharedDefaultActivationFinished {
                expected_revision: revision,
                observation,
            });
        });
    }

    /// Publish while this manager still owns the old actor/route and before
    /// fencing it. No successor can be admitted during this synchronous step.
    pub(super) fn publish_precise_route_invalidation(device_id: &str) {
        let runtimes: Vec<_> = crate::device_access::PCM_STREAM_REGISTRY
            .iter()
            .filter(|entry| entry.key().0 == device_id)
            .map(|entry| Arc::clone(entry.value()))
            .collect();
        for runtime in runtimes {
            runtime.record_route_invalidation();
        }
    }

    fn should_rebuild_default_route(
        is_android: bool,
        trigger: DeviceRefreshTrigger,
        observed_default_changed: bool,
        admission: DefaultRouteAdmission,
    ) -> bool {
        matches!(
            admission,
            DefaultRouteAdmission::BlockedTermination | DefaultRouteAdmission::Rebuilding
        ) || admission == DefaultRouteAdmission::Unavailable
            || trigger == DeviceRefreshTrigger::OutputInvalidated
            || (is_android && trigger == DeviceRefreshTrigger::TopologyNotified)
            || (!is_android && observed_default_changed)
    }

    fn should_track_default_generation(
        is_android: bool,
        has_default_actor: bool,
        has_default_join: bool,
        has_pending_rebuild: bool,
    ) -> bool {
        is_android || has_default_actor || has_default_join || has_pending_rebuild
    }

    #[cfg(feature = "sync-kernel")]
    fn physical_termination_blocks_default_rebuild(
        default_changed: bool,
        default_route: Option<&super::super::local_device::output_slot::SharedOutputRoute>,
        physical_route: Option<&super::super::local_device::output_slot::SharedOutputRoute>,
    ) -> bool {
        default_changed
            && default_route
                .zip(physical_route)
                .is_some_and(|(default_route, physical_route)| std::sync::Arc::ptr_eq(default_route, physical_route))
    }

    async fn reap_pending_physical_terminations(state: &mut DeviceManagerState) {
        let pending = std::mem::take(&mut state.pending_physical_terminations);
        let mut proven = Vec::new();
        for (device_id, mut termination) in pending {
            if termination.missing_join_proof {
                state.pending_physical_terminations.insert(device_id, termination);
                continue;
            }
            let Some(handle) = termination.local_device_handle.take() else {
                tracing::info!(device_id, "pending physical output termination proved");
                continue;
            };
            if !handle.is_finished() {
                termination.local_device_handle = Some(handle);
                state.pending_physical_terminations.insert(device_id, termination);
                continue;
            }
            match handle.await {
                Ok(()) => {
                    Self::cleanup_proven_physical_device_sessions(state, &device_id).await;
                    #[cfg(feature = "sync-kernel")]
                    let finalized = termination
                        .output_route
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .finalize_after_runtime_stop(termination.route_generation)
                        .map_err(
                            |error| tracing::warn!(device_id, %error, "joined physical output finalization was stale"),
                        )
                        .is_ok();
                    #[cfg(not(feature = "sync-kernel"))]
                    let finalized = true;
                    if finalized && let Some(actor_id) = termination.actor_id {
                        proven.push((device_id.clone(), DeviceLostReason::LocalRemovedProven { actor_id }));
                    }
                    tracing::info!(device_id, "pending physical output actor joined");
                }
                Err(error) => {
                    tracing::warn!(device_id, %error, "physical actor join failed without termination proof");
                    termination.missing_join_proof = true;
                    state.pending_physical_terminations.insert(device_id, termination);
                }
            }
        }
        if !proven.is_empty()
            && let Some(zone_manager) = &state.zone_manager
        {
            let _ = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                removed: proven,
                added: Vec::new(),
                fenced_zone_lifetimes: HashMap::new(),
            });
        }
    }

    async fn cleanup_proven_physical_device_sessions(state: &mut DeviceManagerState, device_id: &DeviceId) {
        if let Some(device_access_coordinator) = state.device_access_coordinator.clone() {
            let released_users = device_access_coordinator
                .cleanup_sessions_for_device_without_controller(device_id)
                .await;
            Self::unregister_device_users_for_sessions(state, released_users);
        }
        state.device_users.remove(device_id);
    }

    pub(super) fn physical_runtime_admission_available(state: &DeviceManagerState, device_id: &str) -> bool {
        !state.pending_physical_terminations.contains_key(device_id)
    }

    pub(crate) fn build_device_update_delta(
        removed: Vec<DeviceId>,
        added: Vec<DeviceId>,
        default_changed: bool,
        default_admission: DefaultRouteAdmission,
        proven_default_actor: Option<ractor::ActorId>,
    ) -> (Vec<(DeviceId, DeviceLostReason)>, Vec<DeviceId>) {
        let mut removed_with_reason = removed
            .into_iter()
            .map(|id| (id, DeviceLostReason::LocalRemoved))
            .collect::<Vec<_>>();
        let mut added_ids = added;
        if default_changed {
            let reason = proven_default_actor.map_or(DeviceLostReason::DefaultSwitched, |actor_id| {
                DeviceLostReason::DefaultSwitchedProven { actor_id }
            });
            removed_with_reason.push((DEFAULT_DEVICE_ID.to_string(), reason));
            if default_admission == DefaultRouteAdmission::Ready {
                added_ids.push(DEFAULT_DEVICE_ID.to_string());
            }
        }
        (removed_with_reason, added_ids)
    }

    pub(super) fn fence_default_route_for_rebuild(state: &mut DeviceManagerState) {
        state.default_cpal_device = None;
        state.default_projection_instance_id = None;
        state.default_route_holder_zone_id = None;
        state.default_route_admission = DefaultRouteAdmission::Rebuilding;
    }

    pub(super) fn block_default_route_on_unproved_termination(state: &mut DeviceManagerState) {
        state.default_cpal_device = None;
        state.default_projection_instance_id = None;
        state.default_route_holder_zone_id = None;
        state.default_route_admission = DefaultRouteAdmission::BlockedTermination;
    }

    pub(super) async fn after_proven_default_termination<T, Stop, StopFuture, Continue, ContinueFuture>(
        stop_join: Stop,
        continue_after_join: Continue,
    ) -> Option<T>
    where
        Stop: FnOnce() -> StopFuture,
        StopFuture: std::future::Future<Output = bool>,
        Continue: FnOnce() -> ContinueFuture,
        ContinueFuture: std::future::Future<Output = T>,
    {
        if !stop_join().await {
            return None;
        }
        Some(continue_after_join().await)
    }

    #[cfg(feature = "sync-kernel")]
    fn admitted_default_actor_inputs<D: Clone, R: Clone>(
        admission: DefaultRouteAdmission,
        device: Option<&D>,
        route: Option<&R>,
    ) -> Option<(D, R)> {
        if admission != DefaultRouteAdmission::Ready {
            return None;
        }
        Some((device?.clone(), route?.clone()))
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn capture_default_rebuild_generation(state: &mut DeviceManagerState) {
        if state.default_rebuild_generation.is_some() {
            return;
        }
        state.default_rebuild_generation = state.default_output_route.as_ref().map(|route| {
            route
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .generation()
        });
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn begin_default_route_invalidation(state: &mut DeviceManagerState) -> bool {
        let Some(route) = state.default_output_route.clone() else {
            return state.default_rebuild_generation.is_none();
        };
        Self::publish_precise_route_invalidation(DEFAULT_DEVICE_ID);
        let mut route = route.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = route.generation();
        match route.begin_route_invalidation() {
            Ok(frozen) => {
                state.default_rebuild_generation = Some(generation);
                tracing::info!(
                    generation = generation.get(),
                    binding_count = frozen.len(),
                    "Default route generation fenced for platform invalidation"
                );
                true
            }
            Err(error) => {
                tracing::error!(%error, "Default route could not enter invalidation barrier");
                false
            }
        }
    }

    #[cfg(feature = "sync-kernel")]
    fn fan_out_teardown_unproven(state: &DeviceManagerState, myself: &ActorRef<DeviceManagerMessage>) {
        let Some(zone_manager) = &state.zone_manager else {
            return;
        };
        for delivery in &state.output_route_failure_delivery_outbox.pending_deliveries {
            let _ = zone_manager.cast(ZoneManagerMessage::DeliverOutputRoute {
                delivery: delivery.clone(),
                acknowledge_to: myself.clone(),
            });
        }
    }

    #[cfg(feature = "sync-kernel")]
    fn output_route_failure_matches_device(
        notification: &crate::music_player::types::OutputRouteFailureNotification,
        device_id: &str,
    ) -> bool {
        notification.output_scope.participant_id == device_id || notification.output_scope.output_id == device_id
    }

    #[cfg(feature = "sync-kernel")]
    fn register_output_route_failure_notifications(
        state: &mut DeviceManagerState,
        notifications: Vec<crate::music_player::types::OutputRouteFailureNotification>,
    ) {
        for notification in notifications {
            let zone_id = notification.output_scope.zone_id.clone();
            let zone_lifetime_id = notification.output_scope.zone_lifetime_id;
            if state
                .output_route_failure_delivery_outbox
                .retiring_zone_lifetimes
                .contains_key(&zone_lifetime_id)
            {
                continue;
            }
            if state
                .output_route_failure_delivery_outbox
                .pending_deliveries
                .iter()
                .chain(
                    state
                        .output_route_failure_delivery_outbox
                        .acknowledged_fatal_fences
                        .iter(),
                )
                .any(|pending| {
                    matches!(&pending.payload, crate::music_player::types::ZoneOutputRouteDeliveryPayload::Fatal(existing) if existing == &notification)
                })
            {
                continue;
            }
            let affected_device_ids = [
                notification.output_scope.participant_id.clone(),
                notification.output_scope.output_id.clone(),
            ];
            state
                .output_route_failure_delivery_outbox
                .acknowledged_fatal_fences
                .retain(|delivery| {
                    !matches!(&delivery.payload, crate::music_player::types::ZoneOutputRouteDeliveryPayload::Fatal(existing)
                        if existing.output_scope == notification.output_scope)
                });
            let superseded_ready_epochs = state.output_route_failure_delivery_outbox.pending_deliveries.iter()
                .filter(|delivery| delivery.zone_lifetime_id == zone_lifetime_id
                    && matches!(&delivery.payload, crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready { device_id, .. } if affected_device_ids.contains(device_id)))
                .map(|delivery| delivery.epoch)
                .collect::<HashSet<_>>();
            state.output_route_failure_delivery_outbox.pending_deliveries.retain(|delivery| {
                delivery.zone_lifetime_id != zone_lifetime_id
                    || !matches!(&delivery.payload, crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready { device_id, .. } if affected_device_ids.contains(device_id))
            });
            state
                .output_route_failure_delivery_outbox
                .granted_ready_epochs
                .retain(|epoch| !superseded_ready_epochs.contains(epoch));
            state
                .output_route_failure_delivery_outbox
                .withheld_ready
                .retain(|withheld| {
                    withheld.zone_lifetime_id != zone_lifetime_id || !affected_device_ids.contains(&withheld.device_id)
                });
            state.output_route_failure_delivery_outbox.pending_deliveries.push(
                crate::music_player::types::PendingZoneOutputRouteDelivery {
                    epoch: crate::music_player::types::ZoneDeliveryEpoch::new(),
                    zone_id,
                    zone_lifetime_id,
                    payload: crate::music_player::types::ZoneOutputRouteDeliveryPayload::Fatal(notification),
                },
            );
        }
    }

    #[cfg(feature = "sync-kernel")]
    fn register_committed_output_route_failures(state: &mut DeviceManagerState) {
        let mut routes: Vec<super::super::local_device::output_slot::SharedOutputRoute> = Vec::new();
        let candidates = state
            .default_output_route
            .iter()
            .chain(state.devices.values().map(|device| &device.output_route))
            .chain(
                state
                    .pending_physical_terminations
                    .values()
                    .map(|termination| &termination.output_route),
            );
        for route in candidates {
            if !routes.iter().any(|existing| Arc::ptr_eq(existing, route)) {
                routes.push(route.clone());
            }
        }
        let notifications = routes
            .into_iter()
            .flat_map(|route| {
                route
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .teardown_unproven_notifications()
            })
            .collect();
        Self::register_output_route_failure_notifications(state, notifications);
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn retry_output_route_failure_deliveries(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
    ) {
        Self::register_committed_output_route_failures(state);
        Self::discard_stale_output_route_ready_deliveries(state);
        Self::promote_acknowledged_output_route_replacements(state);
        Self::fan_out_teardown_unproven(state, myself);
        Self::progress_zone_lifetime_retirements(state);
    }

    #[cfg(not(feature = "sync-kernel"))]
    pub(super) fn retry_output_route_failure_deliveries(
        _state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
    ) {
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn acknowledge_output_route_delivery(
        state: &mut DeviceManagerState,
        envelope: &crate::music_player::types::ZoneOutputRouteDeliveryEnvelope,
    ) -> bool {
        let Some(position) = state
            .output_route_failure_delivery_outbox
            .pending_deliveries
            .iter()
            .position(|pending| pending == &envelope.delivery)
        else {
            return false;
        };
        if matches!(
            envelope.delivery.payload,
            crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready { .. }
        ) && !state
            .output_route_failure_delivery_outbox
            .granted_ready_epochs
            .contains(&envelope.delivery.epoch)
        {
            return false;
        }
        let acknowledged = state
            .output_route_failure_delivery_outbox
            .pending_deliveries
            .remove(position);
        match &acknowledged.payload {
            crate::music_player::types::ZoneOutputRouteDeliveryPayload::Fatal(_) => state
                .output_route_failure_delivery_outbox
                .acknowledged_fatal_fences
                .push(acknowledged),
            crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready {
                covered_failure_epochs, ..
            } => {
                state
                    .output_route_failure_delivery_outbox
                    .granted_ready_epochs
                    .remove(&acknowledged.epoch);
                state
                    .output_route_failure_delivery_outbox
                    .acknowledged_fatal_fences
                    .retain(|failure| !covered_failure_epochs.contains(&failure.epoch));
            }
        }
        Self::promote_acknowledged_output_route_replacements(state);
        true
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn prepare_output_route_ready(
        state: &mut DeviceManagerState,
        envelope: &crate::music_player::types::ZoneOutputRouteDeliveryEnvelope,
    ) -> bool {
        let Some(pending) = state
            .output_route_failure_delivery_outbox
            .pending_deliveries
            .iter()
            .find(|pending| *pending == &envelope.delivery)
        else {
            return false;
        };
        let crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready { recovery_token, .. } = &pending.payload
        else {
            return false;
        };
        if !Self::output_route_recovery_token_is_current(state, recovery_token) {
            return false;
        }
        state
            .output_route_failure_delivery_outbox
            .granted_ready_epochs
            .insert(pending.epoch);
        state.zone_manager.as_ref().is_some_and(|zone_manager| {
            zone_manager
                .cast(ZoneManagerMessage::OutputRouteReadyCommitGranted(envelope.clone()))
                .is_ok()
        })
    }

    #[cfg(not(feature = "sync-kernel"))]
    pub(super) fn prepare_output_route_ready(
        _state: &mut DeviceManagerState,
        _envelope: &crate::music_player::types::ZoneOutputRouteDeliveryEnvelope,
    ) -> bool {
        false
    }

    #[cfg(not(feature = "sync-kernel"))]
    pub(super) fn acknowledge_output_route_delivery(
        _state: &mut DeviceManagerState,
        _envelope: &crate::music_player::types::ZoneOutputRouteDeliveryEnvelope,
    ) -> bool {
        false
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn record_output_route_ready_edge(
        state: &mut DeviceManagerState,
        device_id: &str,
    ) -> Option<HashSet<crate::music_player::types::ZoneLifetimeId>> {
        let recovery_token = Self::current_output_route_recovery_token(state, device_id, true)?;
        let mut fences = HashSet::new();
        let mut covered = HashMap::<
            (ZoneId, crate::music_player::types::ZoneLifetimeId),
            HashSet<crate::music_player::types::ZoneDeliveryEpoch>,
        >::new();
        for delivery in state
            .output_route_failure_delivery_outbox
            .pending_deliveries
            .iter()
            .chain(
                state
                    .output_route_failure_delivery_outbox
                    .acknowledged_fatal_fences
                    .iter(),
            )
        {
            let crate::music_player::types::ZoneOutputRouteDeliveryPayload::Fatal(notification) = &delivery.payload
            else {
                continue;
            };
            if Self::output_route_failure_matches_device(notification, device_id) {
                fences.insert(delivery.zone_lifetime_id);
                covered
                    .entry((delivery.zone_id.clone(), delivery.zone_lifetime_id))
                    .or_default()
                    .insert(delivery.epoch);
            }
        }
        for ((zone_id, zone_lifetime_id), covered_failure_epochs) in covered {
            if let Some(withheld) = state
                .output_route_failure_delivery_outbox
                .withheld_ready
                .iter_mut()
                .find(|withheld| {
                    withheld.zone_id == zone_id
                        && withheld.zone_lifetime_id == zone_lifetime_id
                        && withheld.device_id == device_id
                })
            {
                withheld.recovery_token = recovery_token.clone();
                withheld.covered_failure_epochs = covered_failure_epochs;
            } else {
                state.output_route_failure_delivery_outbox.withheld_ready.push(
                    super::state::WithheldOutputRouteReady {
                        zone_id,
                        zone_lifetime_id,
                        device_id: device_id.to_string(),
                        recovery_token: recovery_token.clone(),
                        covered_failure_epochs,
                    },
                );
            }
        }
        Some(fences)
    }

    #[cfg(not(feature = "sync-kernel"))]
    pub(super) fn record_output_route_ready_edge(
        _state: &mut DeviceManagerState,
        _device_id: &str,
    ) -> Option<HashSet<crate::music_player::types::ZoneLifetimeId>> {
        Some(HashSet::new())
    }

    #[cfg(feature = "sync-kernel")]
    fn current_output_route_recovery_token(
        state: &DeviceManagerState,
        device_id: &str,
        require_unbound: bool,
    ) -> Option<crate::music_player::types::OutputRouteRecoveryToken> {
        let (route, default_projection_instance_id) = if device_id == DEFAULT_DEVICE_ID {
            if state.default_route_admission != DefaultRouteAdmission::Ready {
                return None;
            }
            (
                state.default_output_route.as_ref()?,
                Some(state.default_projection_instance_id.clone()?),
            )
        } else {
            if !Self::physical_runtime_admission_available(state, device_id) {
                return None;
            }
            (&state.devices.get(device_id)?.output_route, None)
        };
        let owner = route.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if (require_unbound && !owner.is_available_without_active_binding())
            || (!require_unbound && !owner.is_available())
        {
            return None;
        }
        Some(crate::music_player::types::OutputRouteRecoveryToken {
            route_incarnation_id: owner.route_incarnation_id(),
            canonical_host_backend: owner.identity().host_backend().to_string(),
            canonical_device_id: owner.identity().device_id().to_string(),
            route_generation: owner.generation().get(),
            default_projection_instance_id,
        })
    }

    #[cfg(not(feature = "sync-kernel"))]
    fn current_output_route_recovery_token(
        _state: &DeviceManagerState,
        _device_id: &str,
        _require_unbound: bool,
    ) -> Option<crate::music_player::types::OutputRouteRecoveryToken> {
        None
    }

    #[cfg(feature = "sync-kernel")]
    fn output_route_recovery_token_is_current(
        state: &DeviceManagerState,
        expected: &crate::music_player::types::OutputRouteRecoveryToken,
    ) -> bool {
        if expected.default_projection_instance_id.is_some() {
            return Self::current_output_route_recovery_token(state, DEFAULT_DEVICE_ID, false).as_ref()
                == Some(expected);
        }
        state.devices.keys().any(|device_id| {
            Self::current_output_route_recovery_token(state, device_id, false).as_ref() == Some(expected)
        })
    }

    #[cfg(feature = "sync-kernel")]
    fn discard_stale_output_route_ready_deliveries(state: &mut DeviceManagerState) {
        let stale_epochs = state
            .output_route_failure_delivery_outbox
            .pending_deliveries
            .iter()
            .filter_map(|delivery| match &delivery.payload {
                crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready { recovery_token, .. }
                    if !Self::output_route_recovery_token_is_current(state, recovery_token) =>
                {
                    Some(delivery.epoch)
                }
                _ => None,
            })
            .collect::<HashSet<_>>();
        state
            .output_route_failure_delivery_outbox
            .pending_deliveries
            .retain(|delivery| !stale_epochs.contains(&delivery.epoch));
        state
            .output_route_failure_delivery_outbox
            .granted_ready_epochs
            .retain(|epoch| !stale_epochs.contains(epoch));
        let stale_withheld = state
            .output_route_failure_delivery_outbox
            .withheld_ready
            .iter()
            .enumerate()
            .filter_map(|(index, withheld)| {
                (!Self::output_route_recovery_token_is_current(state, &withheld.recovery_token)).then_some(index)
            })
            .collect::<Vec<_>>();
        for index in stale_withheld.into_iter().rev() {
            state.output_route_failure_delivery_outbox.withheld_ready.remove(index);
        }
    }

    #[cfg(feature = "sync-kernel")]
    fn promote_acknowledged_output_route_replacements(state: &mut DeviceManagerState) {
        let ready = state
            .output_route_failure_delivery_outbox
            .withheld_ready
            .iter()
            .enumerate()
            .filter_map(|(index, withheld)| {
                let still_blocked = state
                    .output_route_failure_delivery_outbox
                    .pending_deliveries
                    .iter()
                    .any(|delivery| {
                        withheld.covered_failure_epochs.contains(&delivery.epoch)
                            && matches!(
                                delivery.payload,
                                crate::music_player::types::ZoneOutputRouteDeliveryPayload::Fatal(_)
                            )
                    });
                (!still_blocked && Self::output_route_recovery_token_is_current(state, &withheld.recovery_token))
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        for index in ready.into_iter().rev() {
            let withheld = state.output_route_failure_delivery_outbox.withheld_ready.remove(index);
            let mut covered_failure_epochs = withheld.covered_failure_epochs.into_iter().collect::<Vec<_>>();
            covered_failure_epochs.sort_by_key(|epoch| format!("{epoch:?}"));
            state.output_route_failure_delivery_outbox.pending_deliveries.push(
                crate::music_player::types::PendingZoneOutputRouteDelivery {
                    epoch: crate::music_player::types::ZoneDeliveryEpoch::new(),
                    zone_id: withheld.zone_id,
                    zone_lifetime_id: withheld.zone_lifetime_id,
                    payload: crate::music_player::types::ZoneOutputRouteDeliveryPayload::Ready {
                        device_id: withheld.device_id,
                        recovery_token: withheld.recovery_token,
                        covered_failure_epochs,
                    },
                },
            );
        }
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn terminate_output_route_deliveries(
        state: &mut DeviceManagerState,
        termination: crate::music_player::types::ZoneOutputRouteDeliveryTermination,
    ) {
        let retired_epochs = state
            .output_route_failure_delivery_outbox
            .pending_deliveries
            .iter()
            .filter(|delivery| {
                delivery.zone_id == termination.zone_id && delivery.zone_lifetime_id == termination.zone_lifetime_id
            })
            .map(|delivery| delivery.epoch)
            .collect::<HashSet<_>>();
        state
            .output_route_failure_delivery_outbox
            .pending_deliveries
            .retain(|delivery| {
                delivery.zone_id != termination.zone_id || delivery.zone_lifetime_id != termination.zone_lifetime_id
            });
        state
            .output_route_failure_delivery_outbox
            .acknowledged_fatal_fences
            .retain(|delivery| {
                delivery.zone_id != termination.zone_id || delivery.zone_lifetime_id != termination.zone_lifetime_id
            });
        state
            .output_route_failure_delivery_outbox
            .withheld_ready
            .retain(|withheld| {
                withheld.zone_id != termination.zone_id || withheld.zone_lifetime_id != termination.zone_lifetime_id
            });
        state
            .output_route_failure_delivery_outbox
            .granted_ready_epochs
            .retain(|epoch| !retired_epochs.contains(epoch));
        state
            .output_route_failure_delivery_outbox
            .retiring_zone_lifetimes
            .entry(termination.zone_lifetime_id)
            .or_insert(termination);
        Self::progress_zone_lifetime_retirements(state);
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn complete_zone_lifetime_retirement(
        state: &mut DeviceManagerState,
        termination: &crate::music_player::types::ZoneOutputRouteDeliveryTermination,
    ) -> bool {
        if state
            .output_route_failure_delivery_outbox
            .retiring_zone_lifetimes
            .get(&termination.zone_lifetime_id)
            != Some(termination)
        {
            return false;
        }
        state
            .output_route_failure_delivery_outbox
            .retiring_zone_lifetimes
            .remove(&termination.zone_lifetime_id);
        true
    }

    #[cfg(not(feature = "sync-kernel"))]
    pub(super) fn complete_zone_lifetime_retirement(
        _state: &mut DeviceManagerState,
        _termination: &crate::music_player::types::ZoneOutputRouteDeliveryTermination,
    ) -> bool {
        false
    }

    #[cfg(feature = "sync-kernel")]
    fn progress_zone_lifetime_retirements(state: &DeviceManagerState) {
        let Some(zone_manager) = &state.zone_manager else {
            return;
        };
        for termination in state
            .output_route_failure_delivery_outbox
            .retiring_zone_lifetimes
            .values()
        {
            let lifetime = termination.zone_lifetime_id;
            let outbox_references = state
                .output_route_failure_delivery_outbox
                .pending_deliveries
                .iter()
                .chain(
                    state
                        .output_route_failure_delivery_outbox
                        .acknowledged_fatal_fences
                        .iter(),
                )
                .any(|delivery| delivery.zone_lifetime_id == lifetime)
                || state
                    .output_route_failure_delivery_outbox
                    .withheld_ready
                    .iter()
                    .any(|ready| ready.zone_lifetime_id == lifetime);
            let default_references = state.default_output_route.as_ref().is_some_and(|route| {
                route
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .references_zone_lifetime(lifetime)
            });
            let physical_references = state.devices.values().any(|device| {
                device
                    .output_route
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .references_zone_lifetime(lifetime)
            }) || state.pending_physical_terminations.values().any(|termination| {
                termination
                    .output_route
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .references_zone_lifetime(lifetime)
            });
            if !outbox_references && !default_references && !physical_references {
                let _ = zone_manager.cast(ZoneManagerMessage::ZoneOutputRouteLifetimeQuiesced(termination.clone()));
            }
        }
    }

    #[cfg(not(feature = "sync-kernel"))]
    pub(super) fn terminate_output_route_deliveries(
        _state: &mut DeviceManagerState,
        _termination: crate::music_player::types::ZoneOutputRouteDeliveryTermination,
    ) {
    }

    #[cfg(feature = "sync-kernel")]
    fn commit_and_fan_out_teardown_unproven(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        route: &super::super::local_device::output_slot::SharedOutputRoute,
        generation: super::super::local_device::renderer_binding::RouteGeneration,
    ) {
        let (notifications, committed) = {
            let mut owner = route.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !owner.route_invalidation_is_pending_for(generation) {
                tracing::warn!(
                    generation = generation.get(),
                    "route-local proof gap did not own a route invalidation barrier"
                );
                return;
            }
            let committed = owner.mark_route_teardown_unproven(generation);
            let notifications = owner.teardown_unproven_notifications();
            (notifications, committed)
        };
        if let Err(error) = committed {
            tracing::error!(%error, generation = generation.get(), "output route proof gap could not be committed");
            return;
        }
        Self::register_output_route_failure_notifications(state, notifications);
        Self::fan_out_teardown_unproven(state, myself);
    }

    #[cfg(feature = "sync-kernel")]
    fn can_resume_default_route_invalidation(state: &DeviceManagerState) -> bool {
        let Some(generation) = state.default_rebuild_generation else {
            return false;
        };
        state.default_output_route.as_ref().is_some_and(|route| {
            route
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .route_invalidation_is_pending_for(generation)
        })
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn finish_default_generation_for_platform(
        uses_invalidation_barrier: bool,
        route: &super::super::local_device::output_slot::SharedOutputRoute,
        before: super::super::local_device::renderer_binding::RouteGeneration,
        rebuild_generation: &mut Option<super::super::local_device::renderer_binding::RouteGeneration>,
    ) -> bool {
        let finished = if !uses_invalidation_barrier {
            Self::advance_default_generation_if_unchanged(route, before)
        } else {
            let mut route = route.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if route.generation() != before {
                return false;
            }
            let identity = route.identity().clone();
            route.finish_route_invalidation(identity).is_ok()
        };
        if finished {
            *rebuild_generation = None;
        }
        finished
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn capture_failed_default_actor_generation(state: &mut DeviceManagerState) {
        if state.default_rebuild_generation.is_some() {
            return;
        }
        state.default_rebuild_generation = state
            .default_local_device_route_generation
            .as_ref()
            .map(|generation| *generation.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
            .or_else(|| {
                state.default_output_route.as_ref().map(|route| {
                    route
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .generation()
                })
            });
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn advance_default_generation_if_unchanged(
        route: &super::super::local_device::output_slot::SharedOutputRoute,
        before: super::super::local_device::renderer_binding::RouteGeneration,
    ) -> bool {
        let mut route = route.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if route.generation() != before {
            return true;
        }
        if !route.is_available_without_active_binding() {
            return false;
        }
        let identity = route.identity().clone();
        route.advance_available_generation(identity).is_ok()
    }

    pub(super) fn default_output_device_from_descriptor<D: Clone>(
        is_windows: bool,
        default: &EnumeratedDefaultOutput<D>,
        physical_device: impl FnOnce(&str) -> Option<D>,
    ) -> Option<D> {
        if is_windows {
            // WASAPI's default handle auto-routes independently of our physical
            // route lifecycle. Use the matching endpoint for explicit reopen.
            physical_device(&default.id)
        } else {
            Some(default.cpal_device.clone())
        }
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn default_output_route_from_descriptor<D>(
        default: &EnumeratedDefaultOutput<D>,
        devices: &std::collections::HashMap<DeviceId, super::DeviceRuntimeInfo>,
        previous_logical_route: Option<super::super::local_device::output_slot::SharedOutputRoute>,
    ) -> Option<super::super::local_device::output_slot::SharedOutputRoute> {
        Self::default_output_route_from_descriptor_for_platform(
            cfg!(any(target_os = "android", target_os = "ios")),
            default,
            devices,
            previous_logical_route,
        )
    }

    #[cfg(feature = "sync-kernel")]
    fn default_output_route_from_descriptor_for_platform<D>(
        is_logical_default: bool,
        default: &EnumeratedDefaultOutput<D>,
        devices: &std::collections::HashMap<DeviceId, super::DeviceRuntimeInfo>,
        previous_logical_route: Option<super::super::local_device::output_slot::SharedOutputRoute>,
    ) -> Option<super::super::local_device::output_slot::SharedOutputRoute> {
        match default_route_policy(is_logical_default, devices.contains_key(&default.id)) {
            DefaultRoutePolicy::SystemLogical => previous_logical_route.or_else(|| {
                Some(super::super::local_device::output_slot::OutputRouteOwner::shared(
                    default.canonical_identity.clone(),
                ))
            }),
            DefaultRoutePolicy::MatchingPhysical => {
                devices.get(&default.id).map(|runtime| runtime.output_route.clone())
            }
            DefaultRoutePolicy::Unavailable => None,
        }
    }

    pub(super) fn next_actor_instance_id(state: &mut DeviceManagerState) -> u64 {
        state.actor_instance_counter = state.actor_instance_counter.wrapping_add(1);
        state.actor_instance_counter
    }

    pub(super) fn new_default_projection_instance_id() -> String {
        uuid::Uuid::now_v7().to_string()
    }

    pub(super) fn unregister_device_users_for_sessions(
        state: &mut DeviceManagerState,
        released_users: Vec<(DeviceId, DeviceUser)>,
    ) {
        for (device_id, user) in released_users {
            if let Some(users) = state.device_users.get_mut(&device_id) {
                users.remove(&user);
                if users.is_empty() {
                    state.device_users.remove(&device_id);
                }
            }
        }
    }

    pub(super) fn new_local_device_instance_id() -> String {
        uuid::Uuid::now_v7().to_string()
    }

    fn audio_device_info_from_enumeration(
        info: super::EnumeratedLocalDeviceInfo,
        device_instance_id: String,
    ) -> AudioDeviceInfo {
        AudioDeviceInfo {
            id: info.id,
            device_instance_id,
            name: info.name,
            device_type: info.device_type,
            description: info.description,
            supported_output_configs: info.supported_output_configs,
            default_output_config: info.default_output_config,
            direct_capable: info.direct_capable,
            supports_exclusive: info.supports_exclusive,
            volume_settings: info.volume_settings,
        }
    }

    pub(super) fn build_local_runtime_from_enumeration(
        runtime: super::EnumeratedLocalRuntimeInfo,
    ) -> super::DeviceRuntimeInfo {
        #[cfg(feature = "sync-kernel")]
        let output_route =
            super::super::local_device::output_slot::OutputRouteOwner::shared(runtime.canonical_identity);
        super::DeviceRuntimeInfo {
            info: Self::audio_device_info_from_enumeration(runtime.info, Self::new_local_device_instance_id()),
            occupancy: runtime.occupancy,
            cpal_device: runtime.cpal_device.into(),
            #[cfg(feature = "sync-kernel")]
            output_route,
            local_device: None,
            local_device_handle: None,
        }
    }

    pub(super) fn invalidate_local_runtime_binding(runtime: &mut super::DeviceRuntimeInfo) -> bool {
        let had_local_actor = runtime.local_device.take().is_some();
        if had_local_actor {
            runtime.info.device_instance_id = Self::new_local_device_instance_id();
        }
        runtime.local_device_handle = None;
        had_local_actor
    }

    pub(super) async fn request_and_consume_local_exit(
        actor: Option<ActorRef<LocalDeviceMessage>>,
        handle_slot: &mut Option<super::LocalDeviceJoin>,
        reason: &str,
    ) -> bool {
        if let Some(actor) = &actor {
            actor.stop(Some(reason.to_string()));
        }
        let Some(handle) = handle_slot.as_mut() else {
            if actor.is_some() {
                tracing::error!(reason, "LocalDevice replacement rejected: missing JoinHandle proof");
            }
            return actor.is_none();
        };
        handle.request_stop();
        if !handle.is_finished() {
            return false;
        }
        match handle_slot.take().expect("finished join retained").await {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(reason, %error, "LocalDevice join failed without termination proof");
                false
            }
        }
    }

    fn ensure_default_projection_instance_id(state: &mut DeviceManagerState) -> Option<String> {
        if state.default_route_admission != DefaultRouteAdmission::Ready || state.default_device_id.is_none() {
            state.default_projection_instance_id = None;
            return None;
        }

        if state.default_projection_instance_id.is_none() {
            Self::refresh_default_projection_instance(state, true);
        }

        state.default_projection_instance_id.clone()
    }

    fn default_local_device_actor_name(state: &mut DeviceManagerState) -> Option<String> {
        Self::ensure_default_projection_instance_id(state)
            .map(|projection_instance_id| format!("local_device_default_{projection_instance_id}"))
    }

    fn next_default_projection_instance_id(previous_instance_id: Option<&str>, has_default: bool) -> Option<String> {
        let _ = previous_instance_id;
        has_default.then(Self::new_default_projection_instance_id)
    }

    fn refresh_default_projection_instance(state: &mut DeviceManagerState, has_default: bool) {
        state.default_projection_instance_id =
            Self::next_default_projection_instance_id(state.default_projection_instance_id.as_deref(), has_default);
    }

    pub(super) fn invalidate_default_projection_after_error(state: &mut DeviceManagerState) {
        state.default_route_admission = DefaultRouteAdmission::Unavailable;
        state.default_projection_instance_id = None;
        state.default_route_holder_zone_id = None;
        state.default_cpal_device = None;
        state.default_local_device = None;
        state.default_local_device_handle = None;
        #[cfg(feature = "sync-kernel")]
        {
            state.default_local_device_route_generation = None;
        }
    }

    /// 检查设备是否可用
    pub(super) fn is_device_available(state: &DeviceManagerState, device_id: &str, requesting_zone_id: &str) -> bool {
        // 默认设备只有在显式 handle/route 完整提交后才可用。
        if device_id == DEFAULT_DEVICE_ID {
            return state.default_route_admission == DefaultRouteAdmission::Ready
                && Self::has_default_projection(state);
        }

        let occupancy = if device_id.starts_with(REMOTE_DEVICE_PREFIX) {
            DeviceOccupancy::default()
        } else {
            if !Self::physical_runtime_admission_available(state, device_id) {
                return false;
            }
            let Some(runtime) = state.devices.get(device_id) else {
                return false;
            };
            runtime.occupancy.clone()
        };

        match occupancy {
            DeviceOccupancy::OccupiedOther { .. } => {
                if let Some(users) = state.device_users.get(device_id) {
                    let self_user = DeviceUser::Zone(requesting_zone_id.to_string());
                    users.len() == 1 && users.contains(&self_user)
                } else {
                    false
                }
            }
            DeviceOccupancy::Free | DeviceOccupancy::OccupiedSelf => true,
        }
    }

    /// 获取或创建指定物理设备的 LocalDevice Actor
    pub(super) async fn get_or_create_local_device(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        device_id: &str,
    ) -> Option<ActorRef<LocalDeviceMessage>> {
        #[cfg(feature = "sync-kernel")]
        Self::attach_output_route_policy(state, myself, device_id);
        if state
            .devices
            .get(device_id)
            .and_then(|runtime| runtime.local_device_handle.as_ref())
            .is_some_and(|join| join.stop_started.is_some())
        {
            return None;
        }
        if let Some(existing_actor) = state
            .devices
            .get(device_id)
            .and_then(|runtime| runtime.local_device.as_ref().cloned())
        {
            return Some(existing_actor);
        }
        #[cfg(all(test, feature = "sync-kernel"))]
        if let Some(route) = state
            .devices
            .get(device_id)
            .filter(|runtime| runtime.cpal_device.is_none())
            .map(|runtime| runtime.output_route.clone())
        {
            let actor_instance_id = Self::next_actor_instance_id(state);
            let (actor, handle) = super::super::local_device::tests::spawn_empty_pcm_receiver(
                device_id.to_owned(),
                actor_instance_id,
                myself.clone(),
                route,
            )
            .await;
            let runtime = state
                .devices
                .get_mut(device_id)
                .expect("selected test output remains present");
            runtime.local_device = Some(actor.clone());
            runtime.local_device_handle = Some(handle.into());
            return Some(actor);
        }
        if let Some(cpal_device) = state
            .devices
            .get(device_id)
            .and_then(super::DeviceRuntimeInfo::cpal_device)
        {
            #[cfg(feature = "sync-kernel")]
            let output_route = state
                .devices
                .get(device_id)
                .expect("selected device runtime remains present")
                .output_route
                .clone();
            let actor_instance_id = Self::next_actor_instance_id(state);
            match Actor::spawn_linked(
                Some(format!("local_device_{}", device_id)),
                LocalDevice,
                LocalDeviceArguments {
                    file_feeds: state.file_feeds.clone(),
                    device_id: device_id.to_string(),
                    actor_instance_id,
                    cpal_device,
                    #[cfg(feature = "sync-kernel")]
                    output_route,
                    device_manager: Some(myself.clone()),
                    lifecycle_clock: std::sync::Arc::new(
                        crate::music_player::sync::lifecycle_clock::TokioPreciseLifecycleClock::default(),
                    ),
                },
                myself.get_cell(),
            )
            .await
            {
                Ok((actor, handle)) => {
                    if let Some(runtime) = state.devices.get_mut(device_id) {
                        runtime.local_device = Some(actor.clone());
                        runtime.local_device_handle = Some(handle.into());
                    }
                    Some(actor)
                }
                Err(e) => {
                    tracing::error!(device_id, error = %e, "无法创建 LocalDevice");
                    None
                }
            }
        } else {
            tracing::warn!(device_id, "设备不存在");
            None
        }
    }

    /// 获取或创建默认设备的 LocalDevice Actor
    ///
    /// 默认 handle 由 DeviceManager 显式取得并持有；Android 不查询物理设备 map。
    /// 当系统默认路由变化时，refresh 先终止旧 actor并提交新 generation，随后才允许重建。
    pub(super) async fn get_or_create_default_local_device(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
    ) -> Option<ActorRef<LocalDeviceMessage>> {
        #[cfg(feature = "sync-kernel")]
        Self::attach_output_route_policy(state, myself, DEFAULT_DEVICE_ID);
        let current_default = state.default_device_id.clone();

        if state.default_route_admission != DefaultRouteAdmission::Ready {
            tracing::warn!(
                ?current_default,
                admission = ?state.default_route_admission,
                "默认输出路由未完成准入，拒绝创建或返回 LocalDevice"
            );
            return None;
        }

        if let Some(ref actor) = state.default_local_device {
            return Some(actor.clone());
        }

        let Some(actor_name) = Self::default_local_device_actor_name(state) else {
            tracing::warn!(?current_default, "系统当前无默认输出设备，跳过默认 LocalDevice 创建");
            return None;
        };

        #[cfg(all(test, feature = "sync-kernel"))]
        if state.test_default_activation.is_some()
            && let Some(route) = state.default_output_route.clone()
        {
            let instance = Self::next_actor_instance_id(state);
            let (actor, handle) = super::super::local_device::tests::spawn_empty_pcm_receiver(
                DEFAULT_DEVICE_ID.to_owned(),
                instance,
                myself.clone(),
                route,
            )
            .await;
            state.default_local_device = Some(actor.clone());
            state.default_local_device_handle = Some(handle.into());
            state.default_local_device_instance_id = Some(instance);
            return Some(actor);
        }

        #[cfg(feature = "sync-kernel")]
        let Some((cpal_device, output_route)) = Self::admitted_default_actor_inputs(
            state.default_route_admission,
            state.default_cpal_device.as_ref(),
            state.default_output_route.as_ref(),
        ) else {
            tracing::warn!(?current_default, "默认投影缺少显式 CPAL handle 或 logical route owner");
            return None;
        };
        #[cfg(feature = "sync-kernel")]
        let output_route_generation = output_route
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation();
        #[cfg(feature = "sync-kernel")]
        let route_generation_tracker = std::sync::Arc::new(std::sync::Mutex::new(output_route_generation));
        #[cfg(not(feature = "sync-kernel"))]
        let Some(cpal_device) = state.default_cpal_device.clone() else {
            tracing::warn!(?current_default, "默认投影缺少显式 CPAL default handle");
            return None;
        };

        // 创建新的默认投影 LocalDevice，显式传入 DeviceManager 租赁的 default handle。
        let actor_instance_id = Self::next_actor_instance_id(state);
        match Actor::spawn_linked(
            Some(actor_name.clone()),
            LocalDevice,
            LocalDeviceArguments {
                file_feeds: state.file_feeds.clone(),
                device_id: DEFAULT_DEVICE_ID.to_string(),
                actor_instance_id,
                cpal_device,
                #[cfg(feature = "sync-kernel")]
                output_route,
                device_manager: Some(myself.clone()),
                lifecycle_clock: std::sync::Arc::new(
                    crate::music_player::sync::lifecycle_clock::TokioPreciseLifecycleClock::default(),
                ),
            },
            myself.get_cell(),
        )
        .await
        {
            Ok((actor, handle)) => {
                state.default_local_device_handle = Some(handle.into());
                state.default_local_device = Some(actor.clone());
                state.default_local_device_instance_id = Some(actor_instance_id);
                #[cfg(feature = "sync-kernel")]
                {
                    state.default_local_device_route_generation = Some(route_generation_tracker);
                }
                if state.default_projection_instance_id.is_none() && state.default_device_id.is_some() {
                    Self::refresh_default_projection_instance(state, true);
                }
                Some(actor)
            }
            Err(e) => {
                tracing::error!(actor_name, error = %e, "无法创建默认 LocalDevice");
                None
            }
        }
    }

    /// 刷新设备列表并处理变化
    pub(super) async fn refresh_devices(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        trigger: DeviceRefreshTrigger,
    ) {
        // The existing receiver fixture represents hardware handles with None.
        // Keep production polling/termination consumers, replacing enumeration
        // at exactly the same boundary as that fixture's output opening.
        #[cfg(test)]
        if !state.devices.is_empty() && state.devices.values().all(|runtime| runtime.cpal_device.is_none()) {
            let mut enumeration = Some(
                state
                    .devices
                    .iter()
                    .map(|(id, runtime)| {
                        let info = runtime.info.clone();
                        (
                            id.clone(),
                            super::EnumeratedLocalRuntimeInfo {
                                info: super::EnumeratedLocalDeviceInfo {
                                    id: info.id,
                                    name: info.name,
                                    device_type: info.device_type,
                                    description: info.description,
                                    supported_output_configs: info.supported_output_configs,
                                    default_output_config: info.default_output_config,
                                    direct_capable: info.direct_capable,
                                    supports_exclusive: info.supports_exclusive,
                                    volume_settings: info.volume_settings,
                                },
                                occupancy: runtime.occupancy.clone(),
                                cpal_device: None,
                                #[cfg(feature = "sync-kernel")]
                                canonical_identity: runtime.output_route.lock().unwrap().identity().clone(),
                            },
                        )
                    })
                    .collect(),
            );
            let default_id = state
                .test_default_activation
                .is_some()
                .then(|| state.devices.keys().min().cloned())
                .flatten();
            return Self::refresh_devices_with_enumerators(
                state,
                myself,
                trigger,
                |_| Ok(enumeration.take().expect("one physical enumeration")),
                |_| Ok(default_id.as_ref().map(|id| EnumeratedDefaultOutput {
                    id: id.clone(),
                    cpal_device: None,
                    #[cfg(feature = "sync-kernel")]
                    canonical_identity: super::super::local_device::renderer_binding::CanonicalOutputIdentity::from_authoritative_ids(
                        "hermetic", DEFAULT_DEVICE_ID,
                    ),
                })),
            )
            .await;
        }
        Self::refresh_devices_with_enumerators(state, myself, trigger, enumerate_physical_devices, |host| {
            enumerate_default_output(host).map(|output| output.map(|default| default.map_device(Some)))
        })
        .await
    }

    async fn refresh_devices_with_enumerators(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        trigger: DeviceRefreshTrigger,
        mut physical: impl FnMut(
            &cpal::Host,
        ) -> Result<
            HashMap<DeviceId, super::EnumeratedLocalRuntimeInfo>,
            super::enumerate::EnumerateDevicesError,
        >,
        mut default: impl FnMut(
            &cpal::Host,
        ) -> Result<
            Option<EnumeratedDefaultOutput<Option<cpal::Device>>>,
            super::enumerate::EnumerateDevicesError,
        >,
    ) {
        Self::finish_local_runtime_errors(state).await;
        Self::reap_pending_physical_terminations(state).await;
        let session_unavailable = state.local_audio_session.is_some_and(|session| !session.available);
        // Session availability is visible to remote owners even without a device list delta.
        let session_changed = trigger == DeviceRefreshTrigger::AudioSessionChanged;
        let trigger = match trigger {
            DeviceRefreshTrigger::AudioSessionChanged if session_unavailable => DeviceRefreshTrigger::OutputInvalidated,
            DeviceRefreshTrigger::AudioSessionChanged => DeviceRefreshTrigger::TopologyNotified,
            other => other,
        };
        // A settled interruption has nothing to enumerate. Pending retirement still
        // follows the ordinary join/finalization/proof delivery below.
        if session_unavailable
            && state.default_route_admission == DefaultRouteAdmission::Unavailable
            && state.default_local_device.is_none()
            && state.default_local_device_handle.is_none()
        {
            return Self::commit_local_snapshot_if_ready(state, session_changed);
        }
        #[cfg(feature = "sync-kernel")]
        {
            let overdue = state
                .pending_physical_terminations
                .values()
                .filter(|pending| {
                    pending.missing_join_proof
                        || pending.local_device_handle.as_ref().is_some_and(|join| join.overdue())
                })
                .map(|pending| (pending.output_route.clone(), pending.route_generation))
                .collect::<Vec<_>>();
            for (route, generation) in overdue {
                Self::commit_and_fan_out_teardown_unproven(state, myself, &route, generation);
            }
        }
        let uses_default_route_barrier = cfg!(target_os = "android") || state.local_audio_session.is_some();
        let android_topology_notified = cfg!(target_os = "android")
            && matches!(
                trigger,
                DeviceRefreshTrigger::TopologyNotified | DeviceRefreshTrigger::OutputInvalidated
            );
        let admission_before_refresh = state.default_route_admission;
        let retry_blocked_termination = matches!(
            admission_before_refresh,
            DefaultRouteAdmission::BlockedTermination | DefaultRouteAdmission::Rebuilding
        );
        let should_track_default_generation = Self::should_track_default_generation(
            uses_default_route_barrier,
            state.default_local_device.is_some(),
            state.default_local_device_handle.is_some(),
            {
                #[cfg(feature = "sync-kernel")]
                {
                    state.default_rebuild_generation.is_some()
                }
                #[cfg(not(feature = "sync-kernel"))]
                {
                    false
                }
            },
        );

        let mut old_default_actor = None;
        let old_default_instance_id = state.default_local_device_instance_id.unwrap_or_default();
        #[cfg(feature = "sync-kernel")]
        let mut old_default_generation = state.default_rebuild_generation;
        let mut route_invalidation_started = false;

        if android_topology_notified || retry_blocked_termination || session_unavailable {
            #[cfg(feature = "sync-kernel")]
            {
                let resume_route_invalidation = uses_default_route_barrier
                    && retry_blocked_termination
                    && Self::can_resume_default_route_invalidation(state);
                let begin_route_invalidation = uses_default_route_barrier
                    && !resume_route_invalidation
                    && (android_topology_notified || retry_blocked_termination || session_unavailable);
                if begin_route_invalidation && !Self::begin_default_route_invalidation(state) {
                    Self::block_default_route_on_unproved_termination(state);
                    return Self::commit_local_snapshot_if_ready(state, true);
                }
                route_invalidation_started = resume_route_invalidation || begin_route_invalidation;
                if should_track_default_generation && !route_invalidation_started {
                    Self::capture_default_rebuild_generation(state);
                }
                old_default_generation = state.default_rebuild_generation;
            }
            old_default_actor = state.default_local_device.take();
            Self::fence_default_route_for_rebuild(state);
        }

        let new_devices = if session_unavailable {
            None
        } else {
            match physical(&state.host) {
                Ok(enumeration) => Some(enumeration),
                Err(error) => {
                    tracing::warn!(error = %error, "output-device refresh unavailable; preserving committed snapshot");
                    if android_topology_notified
                        || retry_blocked_termination
                        || trigger == DeviceRefreshTrigger::OutputInvalidated
                    {
                        None
                    } else {
                        Self::mark_local_enumeration_unavailable(state);
                        return;
                    }
                }
            }
        };
        if let Some(devices) = &new_devices {
            state.enumeration_ready = true;
            #[cfg(feature = "sync-kernel")]
            for policy in state.output_route_policies.values() {
                policy
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .update_output_devices(
                        devices
                            .iter()
                            .map(|(id, device)| (id.as_str(), &device.info.description)),
                    );
            }
        }

        // 检测设备变化
        let old_ids: std::collections::HashSet<_> = state.devices.keys().cloned().collect();
        let new_ids: std::collections::HashSet<_> = new_devices
            .as_ref()
            .map(|devices| devices.keys().cloned().collect())
            .unwrap_or_else(|| old_ids.clone());

        let added: Vec<_> = new_ids
            .difference(&old_ids)
            .filter(|device_id| Self::physical_runtime_admission_available(state, device_id))
            .cloned()
            .collect();
        let removed: Vec<_> = old_ids.difference(&new_ids).cloned().collect();

        let observed_default_id = if session_unavailable {
            Some(None)
        } else if cfg!(target_os = "android") {
            None
        } else {
            match default(&state.host) {
                Ok(default) => Some(default.map(|default| default.id)),
                Err(error) => {
                    tracing::warn!(error = %error, "default output observation unavailable");
                    None
                }
            }
        };
        let observed_default_changed =
            observed_default_id.is_some_and(|default_id| default_id != state.default_device_id);
        let default_changed = Self::should_rebuild_default_route(
            cfg!(target_os = "android"),
            trigger,
            observed_default_changed,
            admission_before_refresh,
        );
        #[cfg(feature = "sync-kernel")]
        let pending_blocks_default = state.pending_physical_terminations.values().any(|termination| {
            Self::physical_termination_blocks_default_rebuild(
                default_changed,
                state.default_output_route.as_ref(),
                Some(&termination.output_route),
            )
        });
        #[cfg(not(feature = "sync-kernel"))]
        let pending_blocks_default = default_changed && !state.pending_physical_terminations.is_empty();
        if pending_blocks_default {
            // The retry path must retain the ActorRef so it can issue the
            // actual stop before awaiting the stored JoinHandle. The route is
            // already fenced, so restoring the ref does not reopen callbacks.
            state.default_local_device = old_default_actor;
            Self::block_default_route_on_unproved_termination(state);
            tracing::error!("default rebuild remains fenced by pending physical termination proof");
            return Self::commit_local_snapshot_if_ready(state, true);
        }

        if default_changed && old_default_actor.is_none() && !retry_blocked_termination {
            #[cfg(feature = "sync-kernel")]
            {
                if uses_default_route_barrier
                    && !route_invalidation_started
                    && !Self::begin_default_route_invalidation(state)
                {
                    Self::block_default_route_on_unproved_termination(state);
                    return Self::commit_local_snapshot_if_ready(state, true);
                }
                if should_track_default_generation && !uses_default_route_barrier {
                    Self::capture_default_rebuild_generation(state);
                }
                old_default_generation = state.default_rebuild_generation;
            }
            old_default_actor = state.default_local_device.take();
            Self::fence_default_route_for_rebuild(state);
        }

        let mut proven_default_actor = None;
        let mut reacquired_default = None;
        let mut default_rebuild_failed = false;
        if default_changed {
            Self::publish_precise_route_invalidation(DEFAULT_DEVICE_ID);
            let mut old_default_handle = state.default_local_device_handle.take();
            let device_access_coordinator = state.device_access_coordinator.clone();
            #[cfg(feature = "sync-kernel")]
            let old_default_route = state.default_output_route.clone();
            #[cfg(feature = "sync-kernel")]
            let failed_default_route = state.default_output_route.clone();
            #[cfg(feature = "sync-kernel")]
            let default_rebuild_generation = &mut state.default_rebuild_generation;
            let rebuild_result = Self::after_proven_default_termination(
                || Self::request_and_consume_local_exit(old_default_actor.clone(), &mut old_default_handle, "默认设备拓扑变化"),
                || async move {
                    let released_users = if old_default_instance_id != 0 {
                        if let Some(device_access_coordinator) = device_access_coordinator {
                            Some(
                                device_access_coordinator
                                    .cleanup_sessions_for_old_actor_instance(
                                        &DEFAULT_DEVICE_ID.to_string(),
                                        old_default_instance_id,
                                    )
                                    .await,
                            )
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    #[cfg(feature = "sync-kernel")]
                    let finalized = match (old_default_route.as_ref(), old_default_generation) {
                        (Some(route), Some(before)) => route
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .finalize_after_runtime_stop(before)
                            .map_err(|error| tracing::warn!(%error, generation = before.get(), "default output finalization proof was stale"))
                            .is_ok(),
                        _ => false,
                    };
                    #[cfg(not(feature = "sync-kernel"))]
                    let finalized = true;
                    #[cfg(feature = "sync-kernel")]
                    let route_advance_ok = match (old_default_route, old_default_generation) {
                        (Some(route), Some(before)) => Self::finish_default_generation_for_platform(
                            uses_default_route_barrier,
                            &route,
                            before,
                            default_rebuild_generation,
                        ),
                        (None, None) => true,
                        (Some(_), None) => true,
                        (None, Some(_)) => false,
                    };
                    #[cfg(not(feature = "sync-kernel"))]
                    let route_advance_ok = true;
                    (released_users, route_advance_ok, finalized)
                },
            )
            .await;
            state.default_local_device_handle = old_default_handle;

            if let Some((released_users, route_advance_ok, finalized)) = rebuild_result {
                if finalized {
                    proven_default_actor = old_default_actor.as_ref().map(|actor| actor.get_id());
                }
                state.default_local_device = None;
                if let Some(released_users) = released_users {
                    Self::unregister_device_users_for_sessions(state, released_users);
                }
                state.default_local_device_instance_id = None;
                #[cfg(feature = "sync-kernel")]
                {
                    state.default_local_device_route_generation = None;
                }
                if route_advance_ok && !session_unavailable {
                    reacquired_default = match default(&state.host) {
                        Ok(default) => default,
                        Err(error) => {
                            tracing::warn!(
                                error = %error,
                                "default output reacquire failed after old route termination"
                            );
                            None
                        }
                    };
                } else if !route_advance_ok {
                    Self::block_default_route_on_unproved_termination(state);
                    default_rebuild_failed = true;
                    #[cfg(feature = "sync-kernel")]
                    if uses_default_route_barrier
                        && let (Some(route), Some(generation)) = (&failed_default_route, old_default_generation)
                    {
                        Self::commit_and_fan_out_teardown_unproven(state, myself, route, generation);
                    }
                    tracing::error!("默认逻辑 route generation 等待完整 terminal proof");
                }
            } else {
                // Keep the old identity alongside its pending join; a later retry
                // must deliver proof for this actor, not the replacement.
                state.default_local_device = old_default_actor;
                let still_pending = state
                    .default_local_device_handle
                    .as_ref()
                    .is_some_and(|join| !join.overdue());
                if still_pending {
                    Self::fence_default_route_for_rebuild(state);
                    return Self::commit_local_snapshot_if_ready(state, true);
                }
                Self::block_default_route_on_unproved_termination(state);
                default_rebuild_failed = true;
                #[cfg(feature = "sync-kernel")]
                if uses_default_route_barrier
                    && let (Some(route), Some(generation)) = (&failed_default_route, old_default_generation)
                {
                    Self::commit_and_fan_out_teardown_unproven(state, myself, route, generation);
                }
                tracing::error!("等待旧默认 LocalDevice 停止超时，默认投影保持 fail-closed");
            }
        }

        let mut physical_termination_blocked_default = false;
        let mut proven_local_removals = HashMap::new();
        if !removed.is_empty() {
            struct RetiredRuntime {
                device_id: DeviceId,
                actor_id: Option<ractor::ActorId>,
                runtime: super::DeviceRuntimeInfo,
                actor_present: bool,
                timeout_blocks_default: bool,
                #[cfg(feature = "sync-kernel")]
                route_generation: super::super::local_device::renderer_binding::RouteGeneration,
            }
            tracing::info!(?removed, "移除设备");
            let mut retired = Vec::with_capacity(removed.len());
            for device_id in &removed {
                let Some(mut runtime) = state.devices.remove(device_id) else {
                    continue;
                };
                Self::publish_precise_route_invalidation(device_id);
                if let Some(device_access_coordinator) = state.device_access_coordinator.clone() {
                    let _ = device_access_coordinator
                        .mark_sessions_releasing_for_physical_removal(device_id)
                        .await;
                }
                #[cfg(feature = "sync-kernel")]
                let timeout_blocks_default = Self::physical_termination_blocks_default_rebuild(
                    default_changed,
                    state.default_output_route.as_ref(),
                    Some(&runtime.output_route),
                );
                #[cfg(not(feature = "sync-kernel"))]
                let timeout_blocks_default = default_changed;
                #[cfg(feature = "sync-kernel")]
                let route_generation = {
                    let mut route = runtime
                        .output_route
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let generation = route.generation();
                    if let Err(error) = route.begin_route_invalidation() {
                        tracing::error!(%error, generation = generation.get(), "physical route could not enter invalidation barrier");
                    }
                    generation
                };
                let actor_id = runtime.local_device.as_ref().map(|actor| actor.get_id());
                let actor_present = runtime.local_device.is_some();
                if let Some(actor) = runtime.local_device.take() {
                    // ractor's stop signal changes status asynchronously. Drain first so
                    // admission observes a synchronous non-active status before cleanup;
                    // the stored JoinHandle below remains the terminal/route proof.
                    if let Err(error) = actor.drain() {
                        tracing::warn!(device_id, %error, "physical LocalDevice currentness drain fence was already closed");
                    }
                    actor.stop(Some("设备已断开".to_string()));
                }
                retired.push(RetiredRuntime {
                    device_id: device_id.clone(),
                    actor_id,
                    runtime,
                    actor_present,
                    timeout_blocks_default,
                    #[cfg(feature = "sync-kernel")]
                    route_generation,
                });
            }

            let mut blocks_default = false;
            for mut retired in retired {
                let device_id = retired.device_id;
                let actor_present = retired.actor_present;
                let mut missing_join_proof = actor_present && retired.runtime.local_device_handle.is_none();
                let mut release_proven = !missing_join_proof;
                if let Some(mut handle) = retired.runtime.local_device_handle.take() {
                    handle.request_stop();
                    if !handle.is_finished() {
                        retired.runtime.local_device_handle = Some(handle);
                        release_proven = false;
                    } else {
                        match handle.await {
                            Ok(()) => tracing::info!(device_id, "old LocalDevice actor and output lease released"),
                            Err(error) => {
                                tracing::warn!(device_id, %error, "physical actor join failed without termination proof");
                                missing_join_proof = true;
                                release_proven = false;
                            }
                        }
                    }
                }
                if !release_proven {
                    #[cfg(feature = "sync-kernel")]
                    if missing_join_proof
                        || retired
                            .runtime
                            .local_device_handle
                            .as_ref()
                            .is_some_and(|join| join.overdue())
                    {
                        Self::commit_and_fan_out_teardown_unproven(
                            state,
                            myself,
                            &retired.runtime.output_route,
                            retired.route_generation,
                        );
                    }
                    tracing::warn!(
                        device_id,
                        "physical runtime removed from projection while termination proof remains pending"
                    );
                    state.pending_physical_terminations.insert(
                        device_id,
                        super::PendingPhysicalTermination {
                            actor_id: retired.actor_id,
                            #[cfg(feature = "sync-kernel")]
                            output_route: retired.runtime.output_route,
                            #[cfg(feature = "sync-kernel")]
                            route_generation: retired.route_generation,
                            local_device_handle: retired.runtime.local_device_handle,
                            missing_join_proof,
                        },
                    );
                    blocks_default |= retired.timeout_blocks_default;
                } else {
                    Self::cleanup_proven_physical_device_sessions(state, &device_id).await;
                    #[cfg(feature = "sync-kernel")]
                    let finalized = retired
                        .runtime
                        .output_route
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .finalize_after_runtime_stop(retired.route_generation)
                        .map_err(
                            |error| tracing::warn!(device_id, %error, "physical output finalization proof was stale"),
                        )
                        .is_ok();
                    #[cfg(not(feature = "sync-kernel"))]
                    let finalized = true;
                    if finalized && let Some(actor_id) = retired.actor_id {
                        proven_local_removals.insert(device_id, actor_id);
                    }
                }
            }
            if blocks_default {
                Self::block_default_route_on_unproved_termination(state);
                reacquired_default = None;
                physical_termination_blocked_default = true;
            }
        }
        let has_physical_topology_changes = !added.is_empty() || !removed.is_empty();

        // 合并新增设备和更新现有设备信息（保留已创建的 LocalDevice Actor）
        if let Some(new_devices) = new_devices {
            for (device_id, new_runtime) in new_devices {
                if !Self::physical_runtime_admission_available(state, &device_id) {
                    tracing::warn!(device_id, "physical output re-admission deferred until old actor joins");
                    continue;
                }
                if let Some(existing) = state.devices.get_mut(&device_id) {
                    Self::merge_refreshed_local_runtime(existing, new_runtime, &device_id);
                } else {
                    state
                        .devices
                        .insert(device_id, Self::build_local_runtime_from_enumeration(new_runtime));
                }
            }
        }

        if default_changed && !default_rebuild_failed && !physical_termination_blocked_default {
            #[cfg(feature = "sync-kernel")]
            let previous_logical_route =
                if cfg!(any(target_os = "android", target_os = "ios")) || state.local_audio_session.is_some() {
                    state.default_output_route.clone()
                } else {
                    None
                };
            let new_default_id = reacquired_default.as_ref().map(|default| default.id.clone());
            state.default_cpal_device = reacquired_default.as_ref().and_then(|default| {
                Self::default_output_device_from_descriptor(cfg!(target_os = "windows"), default, |id| {
                    state
                        .devices
                        .get(id)
                        .and_then(super::DeviceRuntimeInfo::cpal_device)
                        .map(Some)
                })
                .flatten()
            });
            #[cfg(feature = "sync-kernel")]
            {
                state.default_output_route = reacquired_default.as_ref().and_then(|default| {
                    Self::default_output_route_from_descriptor_for_platform(
                        cfg!(any(target_os = "android", target_os = "ios")) || state.local_audio_session.is_some(),
                        default,
                        &state.devices,
                        previous_logical_route,
                    )
                });
            }
            state.default_device_id = new_default_id;
            let has_handle = state.default_cpal_device.is_some();
            #[cfg(test)]
            let has_handle = has_handle || (state.test_default_activation.is_some() && reacquired_default.is_some());
            #[cfg(feature = "sync-kernel")]
            let ready = has_handle && state.default_output_route.is_some();
            #[cfg(not(feature = "sync-kernel"))]
            let ready = has_handle;
            state.default_route_admission = if ready {
                DefaultRouteAdmission::Ready
            } else {
                DefaultRouteAdmission::Unavailable
            };
            #[cfg(feature = "sync-kernel")]
            if ready {
                state.default_rebuild_generation = None;
            }
            Self::refresh_default_projection_instance(state, ready);
            Self::refresh_default_route_holder_projection(state);
            tracing::info!(
                default_device_id = ?state.default_device_id,
                admission = ?state.default_route_admission,
                "默认逻辑输出路由已在旧 generation 终止后重取"
            );
        }

        // A retry of the same blocked route has no new removal to deliver.
        // Keep sending the eventual readiness or exact old-instance proof.
        let default_projection_changed = default_changed
            && !(admission_before_refresh == DefaultRouteAdmission::BlockedTermination
                && state.default_route_admission == DefaultRouteAdmission::BlockedTermination
                && proven_default_actor.is_none());
        let has_topology_changes = has_physical_topology_changes || default_projection_changed;
        // A platform route change can return to the same enumerated device ID.
        // Wake only restricted, still-present outputs through the original
        // admission path. Enumeration does not clear the policy: the new
        // prepared output must still observe an actual current headphone route.
        let restricted_route_candidates = if trigger == DeviceRefreshTrigger::TopologyNotified {
            state
                .output_route_policies
                .iter()
                .filter_map(|(id, policy)| {
                    let present = if id == DEFAULT_DEVICE_ID {
                        state.default_route_admission == DefaultRouteAdmission::Ready
                    } else {
                        state.devices.contains_key(id)
                    };
                    (present
                        && policy
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .snapshot()
                            .headphones_disconnected)
                        .then(|| id.clone())
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if !has_topology_changes && restricted_route_candidates.is_empty() {
            return Self::commit_local_snapshot_if_ready(state, session_changed);
        }

        if has_topology_changes {
            tracing::info!(
                recovery_stage = "device_refresh",
                action = "enumeration_changed",
                added_count = added.len(),
                removed_count = removed.len(),
                default_changed = default_projection_changed,
                "Detected local device topology delta"
            );

            if !added.is_empty() {
                tracing::info!(?added, "新增设备");
            }

            // 设备变化时通知前端
            if let Some(ref emit_sender) = state.emit_sender {
                emit_sender.devices_changed(()).await;
            }
        }

        let (mut removed_with_reason, mut added_ids) = Self::build_device_update_delta(
            removed,
            added,
            default_projection_changed,
            state.default_route_admission,
            proven_default_actor,
        );
        for candidate in restricted_route_candidates {
            if !added_ids.contains(&candidate) {
                added_ids.push(candidate);
            }
        }
        for (device_id, reason) in &mut removed_with_reason {
            if let Some(actor_id) = proven_local_removals.remove(device_id) {
                *reason = DeviceLostReason::LocalRemovedProven { actor_id };
            }
        }
        let mut fenced_zone_lifetimes = HashMap::new();
        let added_ids = added_ids
            .into_iter()
            .filter(|device_id| {
                let Some(fences) = Self::record_output_route_ready_edge(state, device_id) else {
                    return false;
                };
                fenced_zone_lifetimes.insert(device_id.clone(), fences);
                true
            })
            .collect();
        if let Some(ref zone_manager) = state.zone_manager {
            let _ = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                removed: removed_with_reason,
                added: added_ids,
                fenced_zone_lifetimes,
            });
        }

        // A real route event may restore a restricted device without changing
        // its ID. Wake remote owners via the same committed snapshot as local zones.
        Self::commit_local_snapshot_if_ready(state, true);
    }

    fn merge_refreshed_local_runtime(
        existing: &mut super::DeviceRuntimeInfo,
        new_runtime: super::EnumeratedLocalRuntimeInfo,
        device_id: &str,
    ) {
        // 设备仍存在：更新信息和 cpal 引用，保留 local_device actor
        let preserved_instance_id = existing.info.device_instance_id.clone();
        existing.info = Self::audio_device_info_from_enumeration(new_runtime.info, preserved_instance_id);
        existing.cpal_device = new_runtime.cpal_device.into();
        tracing::trace!(
            device_id,
            "Local device refresh merged enumeration facts without rotating public instance"
        );
    }
}

#[cfg(test)]
mod tests {

    #[cfg(feature = "sync-kernel")]
    use crate::music_player::actors::local_device::output_slot::OutputRouteOwner;
    #[cfg(feature = "sync-kernel")]
    use crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity;
    #[cfg(feature = "sync-kernel")]
    use sendspin::audio::{RendererOwner, RendererQueueLimits};

    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Instant;

    use iroh::SecretKey;
    use lianyin_share::EndpointId;
    use lianyin_share::structs::player_state::{DEFAULT_DEVICE_ID, DEFAULT_ZONE_ID, DeviceOccupancy};
    use ractor::{Actor, ActorProcessingErr, ActorRef};

    use super::DeviceManager;
    use crate::device_access::{DeviceAccessCoordinator, DeviceSession, DeviceSessionState};
    use crate::music_player::actors::device_manager::{
        DefaultRouteAdmission, DeviceManagerState, DeviceRefreshTrigger,
    };
    use crate::music_player::types::{
        DeviceId, DeviceLostReason, DeviceManagerMessage, DeviceUser, LocalDeviceMessage,
        OutputRouteFailureNotification, PendingZoneOutputRouteDelivery, RendererOutputScope, SessionLifecycleReason,
        ZoneIncarnationId, ZoneManagerMessage, ZoneOutputRouteDeliveryEnvelope, ZoneOutputRouteDeliveryPayload,
    };

    struct NoopDeviceManagerActor;

    #[tokio::test]
    async fn ios_audio_session_interruption_blocks_poll_reopen_and_older_restore() {
        use lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke;
        let mut state = test_state(Some("ios-default"), Some("initial"));
        let (manager, join) = Actor::spawn(None, NoopDeviceManagerActor, ()).await.unwrap();
        for observation in [
            ReportLocalAudioSessionInvoke {
                revision: 3,
                available: false,
            },
            ReportLocalAudioSessionInvoke {
                revision: 2,
                available: true,
            },
        ] {
            let (reply, response) = tokio::sync::oneshot::channel();
            <DeviceManager as Actor>::handle(
                &DeviceManager,
                manager.clone(),
                DeviceManagerMessage::ReportLocalAudioSession {
                    observation,
                    reply: reply.into(),
                },
                &mut state,
            )
            .await
            .unwrap();
            response.await.unwrap();
        }
        assert_eq!(state.default_route_admission, DefaultRouteAdmission::Unavailable);
        let mut enumerated = false;
        DeviceManager::refresh_devices_with_enumerators(
            &mut state,
            &manager,
            DeviceRefreshTrigger::Poll,
            |_| {
                enumerated = true;
                Ok(HashMap::new())
            },
            |_| Ok(None),
        )
        .await;
        assert!(
            !enumerated,
            "interruption must fence periodic enumeration before output admission"
        );
        assert_eq!(
            state.local_audio_session,
            Some(ReportLocalAudioSessionInvoke {
                revision: 3,
                available: false
            })
        );
        manager.stop(None);
        join.await.unwrap();
    }

    struct PhysicalRemovalLocalDeviceActor;

    struct OutputRouteFailureRecordingZoneManager;

    #[derive(Debug)]
    enum OutputRouteDeliveryEvent {
        Delivery(PendingZoneOutputRouteDelivery),
        Added,
        Removed(Vec<(DeviceId, DeviceLostReason)>),
        Granted(ZoneOutputRouteDeliveryEnvelope),
    }

    #[ractor::async_trait]
    impl Actor for OutputRouteFailureRecordingZoneManager {
        type Msg = ZoneManagerMessage;
        type State = tokio::sync::mpsc::UnboundedSender<OutputRouteDeliveryEvent>;
        type Arguments = tokio::sync::mpsc::UnboundedSender<OutputRouteDeliveryEvent>;

        async fn pre_start(
            &self,
            _myself: ActorRef<Self::Msg>,
            args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(args)
        }

        async fn handle(
            &self,
            _myself: ActorRef<Self::Msg>,
            message: Self::Msg,
            state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            match message {
                ZoneManagerMessage::DeliverOutputRoute {
                    delivery,
                    acknowledge_to: _,
                } => {
                    let _ = state.send(OutputRouteDeliveryEvent::Delivery(delivery));
                }
                ZoneManagerMessage::OutputRouteReadyCommitGranted(envelope) => {
                    let _ = state.send(OutputRouteDeliveryEvent::Granted(envelope));
                }
                ZoneManagerMessage::DevicesUpdated { added, .. } if !added.is_empty() => {
                    let _ = state.send(OutputRouteDeliveryEvent::Added);
                }
                ZoneManagerMessage::DevicesUpdated { removed, .. }
                    if removed.iter().any(|(_, reason)| {
                        matches!(
                            reason,
                            DeviceLostReason::LocalRemovedProven { .. }
                                | DeviceLostReason::DefaultSwitchedProven { .. }
                                | DeviceLostReason::LocalRuntimeError(_)
                        )
                    }) =>
                {
                    let _ = state.send(OutputRouteDeliveryEvent::Removed(removed));
                }
                _ => {}
            }
            Ok(())
        }
    }

    #[ractor::async_trait]
    impl Actor for NoopDeviceManagerActor {
        type Msg = DeviceManagerMessage;
        type State = ();
        type Arguments = ();

        async fn pre_start(
            &self,
            _myself: ActorRef<Self::Msg>,
            _args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(())
        }

        async fn handle(
            &self,
            _myself: ActorRef<Self::Msg>,
            _message: Self::Msg,
            _state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            Ok(())
        }
    }

    #[ractor::async_trait]
    impl Actor for PhysicalRemovalLocalDeviceActor {
        type Msg = LocalDeviceMessage;
        type State = ();
        type Arguments = ();

        async fn pre_start(
            &self,
            _myself: ActorRef<Self::Msg>,
            _args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(())
        }

        async fn handle(
            &self,
            _myself: ActorRef<Self::Msg>,
            _message: Self::Msg,
            _state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            Ok(())
        }
    }

    struct DelayedDefaultStop;

    // T2: delayed retirement and the real DM request/reply consumer; native
    // enumeration is outside this ownership test.
    #[tokio::test]
    async fn default_output_replacement_waits_for_owner_and_returns_successor_or_failure() {
        let mut state = test_state(Some("default"), Some("old"));
        let (release, stopped) = tokio::sync::oneshot::channel();
        let (old, old_join) = Actor::spawn(None, DelayedDefaultStop, stopped).await.unwrap();
        let (manager, manager_join) = Actor::spawn(None, NoopDeviceManagerActor, ()).await.unwrap();
        state.default_local_device = Some(old.clone());
        state.default_local_device_handle = Some(old_join.into());
        assert!(
            !DeviceManager::request_and_consume_local_exit(
                Some(old.clone()),
                &mut state.default_local_device_handle,
                "replacement test"
            )
            .await
        );
        DeviceManager::fence_default_route_for_rebuild(&mut state);
        let (reply, mut result) = tokio::sync::oneshot::channel();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            manager.clone(),
            DeviceManagerMessage::ReplaceDefaultOutput {
                zone_id: "replacement-zone".to_owned(),
                expected_actor_id: old.get_id(),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
        assert!(matches!(
            result.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        // Keep the cancelled receiver alive: abort timing must not be the
        // mechanism that prevents a later acquisition after Unregister.
        let (cancel_reply, cancel_result) = tokio::sync::oneshot::channel();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            manager.clone(),
            DeviceManagerMessage::ReplaceDefaultOutput {
                zone_id: "cancelled-zone".to_owned(),
                expected_actor_id: old.get_id(),
                reply: cancel_reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            manager.clone(),
            DeviceManagerMessage::UnregisterDeviceUsage {
                device_id: DEFAULT_DEVICE_ID.to_owned(),
                user: DeviceUser::Zone("cancelled-zone".to_owned()),
            },
            &mut state,
        )
        .await
        .unwrap();
        assert_eq!(state.default_replacement_replies.len(), 1);
        #[cfg(feature = "sync-kernel")]
        {
            state.default_output_route = Some(crate::music_player::actors::local_device::output_slot::OutputRouteOwner::shared(
                crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity::from_authoritative_ids("test", "default"),
            ));
            DeviceManager::handle_audio_output_became_noisy(&mut state, &manager).await;
            assert!(
                state.output_route_policies[DEFAULT_DEVICE_ID]
                    .lock()
                    .unwrap()
                    .snapshot()
                    .headphones_disconnected
            );
        }
        release.send(()).unwrap();
        old.get_cell()
            .wait(Some(std::time::Duration::from_secs(1)))
            .await
            .unwrap();
        assert!(
            DeviceManager::request_and_consume_local_exit(
                Some(old.clone()),
                &mut state.default_local_device_handle,
                "replacement test"
            )
            .await
        );
        let (next, next_join) = Actor::spawn(None, PhysicalRemovalLocalDeviceActor, ()).await.unwrap();
        state.default_local_device = Some(next.clone());
        state.default_route_admission = DefaultRouteAdmission::Ready;
        state.default_projection_instance_id = Some("next".to_owned());
        DeviceManager::finish_default_replacement_requests(&mut state, &manager).await;
        assert_eq!(result.await.unwrap().unwrap().get_id(), next.get_id());
        assert!(cancel_result.await.is_err());
        assert!(!state.device_users[DEFAULT_DEVICE_ID].contains(&DeviceUser::Zone("cancelled-zone".to_owned())));
        #[cfg(feature = "sync-kernel")]
        {
            assert!(state.default_replacement_replies.is_empty());
            let policy = state.output_route_policies[DEFAULT_DEVICE_ID].clone();
            let version = policy.lock().unwrap().snapshot().version;
            policy.lock().unwrap().resume(version);
            assert!(!policy.lock().unwrap().snapshot().headphones_disconnected);
            assert!(
                !state
                    .default_output_route
                    .as_ref()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .has_output_bindings()
            );
            DeviceManager::handle_audio_output_became_noisy(&mut state, &manager).await;
            assert!(policy.lock().unwrap().snapshot().headphones_disconnected);
            // A controller with neither local use nor bindings is unaffected.
            state.device_users.clear();
            let version = policy.lock().unwrap().snapshot().version;
            policy.lock().unwrap().resume(version);
            DeviceManager::handle_audio_output_became_noisy(&mut state, &manager).await;
            assert!(!policy.lock().unwrap().snapshot().headphones_disconnected);
        }
        // A late request for the retired instance must not stop its successor.
        let (reply, result) = tokio::sync::oneshot::channel();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            manager.clone(),
            DeviceManagerMessage::ReplaceDefaultOutput {
                zone_id: "replacement-zone".to_owned(),
                expected_actor_id: old.get_id(),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
        assert_eq!(result.await.unwrap().unwrap().get_id(), next.get_id());
        state.default_route_admission = DefaultRouteAdmission::BlockedTermination;
        let (reply, result) = tokio::sync::oneshot::channel();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            manager.clone(),
            DeviceManagerMessage::ReplaceDefaultOutput {
                zone_id: "replacement-zone".to_owned(),
                expected_actor_id: next.get_id(),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
        assert!(result.await.unwrap().is_none());
        next.stop(None);
        next_join.await.unwrap();
        manager.stop(None);
        manager_join.await.unwrap();
    }

    #[tokio::test]
    async fn default_output_replacement_enumeration_error_never_returns_old_actor() {
        let mut state = test_state(Some("default"), Some("old"));
        let (release, stopped) = tokio::sync::oneshot::channel();
        let (old, old_join) = Actor::spawn(None, DelayedDefaultStop, stopped).await.unwrap();
        let (manager, manager_join) = Actor::spawn(None, NoopDeviceManagerActor, ()).await.unwrap();
        state.default_local_device = Some(old.clone());
        state.default_local_device_handle = Some(old_join.into());
        let (reply, mut result) = tokio::sync::oneshot::channel();
        state
            .default_replacement_replies
            .push(("replacement-zone".to_owned(), reply.into()));
        DeviceManager::refresh_devices_with_enumerators(
            &mut state,
            &manager,
            DeviceRefreshTrigger::OutputInvalidated,
            |_| {
                Err(super::super::enumerate::EnumerateDevicesError::OutputDevices(
                    cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable),
                ))
            },
            |_| Ok(None),
        )
        .await;
        DeviceManager::finish_default_replacement_requests(&mut state, &manager).await;
        assert_eq!(state.default_route_admission, DefaultRouteAdmission::Rebuilding);
        assert!(matches!(
            result.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        release.send(()).unwrap();
        old.get_cell()
            .wait(Some(std::time::Duration::from_secs(1)))
            .await
            .unwrap();
        DeviceManager::refresh_devices_with_enumerators(
            &mut state,
            &manager,
            DeviceRefreshTrigger::Poll,
            |_| {
                Err(super::super::enumerate::EnumerateDevicesError::OutputDevices(
                    cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable),
                ))
            },
            |_| Ok(None),
        )
        .await;
        DeviceManager::finish_default_replacement_requests(&mut state, &manager).await;
        assert!(result.await.unwrap().is_none());
        assert!(state.default_local_device.is_none());
        manager.stop(None);
        manager_join.await.unwrap();
    }

    #[ractor::async_trait]
    impl Actor for DelayedDefaultStop {
        type Msg = LocalDeviceMessage;
        type State = Option<tokio::sync::oneshot::Receiver<()>>;
        type Arguments = tokio::sync::oneshot::Receiver<()>;

        async fn pre_start(
            &self,
            _myself: ActorRef<Self::Msg>,
            args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(Some(args))
        }

        async fn post_stop(
            &self,
            _myself: ActorRef<Self::Msg>,
            state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            state.take().expect("stop gate").await.expect("release stop");
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn default_rebuild_proof_survives_termination_event_after_join_timeout() {
        let mut state = test_state(Some("test-default"), Some("old-default"));
        let (release, stopped) = tokio::sync::oneshot::channel();
        let (actor, handle) = Actor::spawn(None, DelayedDefaultStop, stopped).await.unwrap();
        let (manager, manager_handle) = Actor::spawn(None, NoopDeviceManagerActor, ()).await.unwrap();
        let actor_id = actor.get_id();
        state.default_local_device = Some(actor.clone());
        state.default_local_device_handle = Some(handle.into());
        assert!(
            !DeviceManager::request_and_consume_local_exit(
                Some(actor.clone()),
                &mut state.default_local_device_handle,
                "test rebuild"
            )
            .await
        );
        DeviceManager::block_default_route_on_unproved_termination(&mut state);
        release.send(()).unwrap();
        actor
            .get_cell()
            .wait(Some(std::time::Duration::from_secs(1)))
            .await
            .unwrap();
        <DeviceManager as Actor>::handle_supervisor_evt(
            &DeviceManager,
            manager.clone(),
            ractor::SupervisionEvent::ActorTerminated(actor.get_cell(), None, None),
            &mut state,
        )
        .await
        .unwrap();
        assert_eq!(
            state.default_local_device.as_ref().map(|actor| actor.get_id()),
            Some(actor_id)
        );
        assert!(state.default_local_device_handle.is_some());
        let retiring = state.default_local_device.take();
        assert!(
            DeviceManager::request_and_consume_local_exit(
                retiring.clone(),
                &mut state.default_local_device_handle,
                "test retry"
            )
            .await
        );
        let (removed, _) = DeviceManager::build_device_update_delta(
            vec![],
            vec![],
            true,
            DefaultRouteAdmission::Ready,
            retiring.as_ref().map(|actor| actor.get_id()),
        );
        assert!(
            matches!(removed.as_slice(), [(id, DeviceLostReason::DefaultSwitchedProven { actor_id: proven })]
            if id == DEFAULT_DEVICE_ID && *proven == actor_id)
        );
        manager.stop(None);
        manager_handle.await.unwrap();
    }

    #[cfg(feature = "sync-kernel")]
    #[tokio::test]
    async fn local_termination_proof_is_delivered_after_pending_actor_join() {
        // T2/default under default sync-kernel: the proof crosses actor ownership;
        // only the exit barrier is synthetic, with no hardware or network.
        use crate::music_player::actors::local_device::output_slot::OutputRouteOwner;
        use crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity;
        let mut state = test_state(None, None);
        let (event_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let (zone_manager, zone_manager_handle) = Actor::spawn(None, OutputRouteFailureRecordingZoneManager, event_tx)
            .await
            .expect("spawn topology capture");
        state.zone_manager = Some(zone_manager.clone());
        let (release, stopped) = tokio::sync::oneshot::channel();
        let (actor, handle) = Actor::spawn(None, DelayedDefaultStop, stopped)
            .await
            .expect("spawn physical runtime");
        let actor_id = actor.get_id();
        actor.stop(None);
        let output_route =
            OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids("test", "device-proof"));
        let route_generation = {
            let mut route = output_route.lock().expect("route lock");
            let generation = route.generation();
            route.begin_route_invalidation().expect("invalidate physical output");
            generation
        };
        state.pending_physical_terminations.insert(
            "device-proof".into(),
            super::super::PendingPhysicalTermination {
                actor_id: Some(actor_id),
                output_route,
                route_generation,
                local_device_handle: Some(handle.into()),
                missing_join_proof: false,
            },
        );
        DeviceManager::reap_pending_physical_terminations(&mut state).await;
        assert!(events.try_recv().is_err(), "pending exit is not proof");
        assert!(state.pending_physical_terminations.contains_key("device-proof"));
        release.send(()).expect("allow original actor exit");
        actor
            .get_cell()
            .wait(Some(std::time::Duration::from_secs(1)))
            .await
            .expect("actor exited");
        DeviceManager::reap_pending_physical_terminations(&mut state).await;
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .expect("proof arrives")
            .expect("capture stays alive");
        let OutputRouteDeliveryEvent::Removed(removed) = event else {
            panic!("expected physical removal proof");
        };
        assert!(
            matches!(removed.as_slice(), [(id, DeviceLostReason::LocalRemovedProven { actor_id: proven })]
            if id == "device-proof" && *proven == actor_id)
        );
        assert!(state.pending_physical_terminations.is_empty());
        DeviceManager::reap_pending_physical_terminations(&mut state).await;
        assert!(events.try_recv().is_err(), "joined instance is delivered once");
        zone_manager
            .stop_and_wait(None, Some(std::time::Duration::from_secs(1)))
            .await
            .expect("stop topology capture");
        zone_manager_handle.await.expect("join capture");
    }

    // T2/default: real Actor mailbox, cleanup RPC and supervision ordering cannot
    // be tested by a pure helper. Hardware bootstrap is substituted; channels
    // provide ordering and short virtual-time guards only prevent hangs.
    struct RouteExitDeviceManager;

    #[ractor::async_trait]
    impl Actor for RouteExitDeviceManager {
        type Msg = DeviceManagerMessage;
        type State = DeviceManagerState;
        type Arguments = (
            tokio::sync::oneshot::Sender<bool>,
            Option<crate::music_player::actors::local_device::tests::RouteExitStopGate>,
        );

        async fn pre_start(
            &self,
            myself: ActorRef<Self::Msg>,
            args: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            let (exited, stop_gate) = args;
            use crate::music_player::types::{OutputSlotReservation, StreamExecutionTuple};
            let mut state = test_state(Some("test-default"), Some("test-projection"));
            let execution = StreamExecutionTuple::new(uuid::Uuid::now_v7(), 1, 1);
            let scope = RendererOutputScope::precise_for_test("test-zone", DEFAULT_DEVICE_ID, execution);
            let reservation = OutputSlotReservation::issue_for_test(DEFAULT_DEVICE_ID.into(), scope.clone(), execution);
            state.precise_output_reservations.insert(scope, reservation.clone());
            let (actor, handle) = crate::music_player::actors::local_device::tests::spawn_route_exit_local_device(
                myself,
                reservation,
                exited,
                stop_gate,
            )
            .await;
            state.default_local_device = Some(actor);
            state.default_local_device_handle = Some(handle.into());
            Ok(state)
        }

        async fn handle(
            &self,
            myself: ActorRef<Self::Msg>,
            message: Self::Msg,
            state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            <DeviceManager as Actor>::handle(&DeviceManager, myself, message, state).await
        }

        async fn post_stop(
            &self,
            myself: ActorRef<Self::Msg>,
            state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            <DeviceManager as Actor>::post_stop(&DeviceManager, myself, state).await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn route_lifecycle_exit_release_is_not_blocked_by_manager_join() {
        let (exited, exit_witness) = tokio::sync::oneshot::channel();
        let (manager, handle) = Actor::spawn(None, RouteExitDeviceManager, (exited, None))
            .await
            .unwrap();
        manager
            .cast(DeviceManagerMessage::MarkDeviceError {
                device_id: DEFAULT_DEVICE_ID.into(),
                error: "controlled local output failure".into(),
            })
            .unwrap();
        // No external dependency is delayed. The one-second guard detects the
        // old two-second self-induced join timeout without wall-clock sleeping.
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), exit_witness).await;
        manager.stop(None);
        handle.await.unwrap();
        assert!(
            matches!(result, Ok(Ok(true))),
            "LocalDevice release must reach its live manager without waiting for the join timeout"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn route_lifecycle_exit_manager_shutdown_joins_local_actor() {
        let (exited, mut exit_witness) = tokio::sync::oneshot::channel();
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, stopped) = tokio::sync::oneshot::channel();
        let (manager, handle) = Actor::spawn(None, RouteExitDeviceManager, (exited, Some((entered, stopped))))
            .await
            .unwrap();
        manager.stop(None);
        tokio::time::timeout(std::time::Duration::from_secs(1), started)
            .await
            .unwrap()
            .unwrap();
        let waited_for_child = !handle.is_finished();
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), handle)
            .await
            .expect("manager shutdown must not wait for its closed mailbox")
            .expect("manager task joins");
        assert!(
            waited_for_child,
            "manager shutdown must retain the original child until its exit barrier is released"
        );
        // The manager mailbox is closed: the exact release cannot be acknowledged.
        // The child must finish without pretending its reservation was settled.
        assert_eq!(exit_witness.try_recv(), Ok(false));
    }

    // T2/default: real DM handler/completion and notification delivery require
    // Actor ordering; only hardware/enumeration and delayed child exit are
    // substituted. Hermetic channels and virtual time keep it fast by default.
    #[cfg(feature = "sync-kernel")]
    #[tokio::test(start_paused = true)]
    async fn route_lifecycle_exit_physical_error_reports_deadline_without_forgetting_join() {
        use crate::music_player::actors::local_device::{
            output_slot::OutputRouteOwner, renderer_binding::CanonicalOutputIdentity,
        };
        use crate::music_player::types::AudioDeviceInfo;
        let mut state = test_state(None, None);
        let (events, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let (zone_manager, zone_join) = Actor::spawn(None, OutputRouteFailureRecordingZoneManager, events)
            .await
            .unwrap();
        state.zone_manager = Some(zone_manager.clone());
        let (manager, manager_join) = Actor::spawn(None, NoopDeviceManagerActor, ()).await.unwrap();
        let (release, stopped) = tokio::sync::oneshot::channel();
        let (actor, handle) = Actor::spawn(None, DelayedDefaultStop, stopped).await.unwrap();
        let id = "physical-output".to_string();
        // Enumeration has kept this physical device present. Only its native
        // handle is substituted; error handling and polling completion are real.
        state.devices.insert(
            id.clone(),
            super::super::DeviceRuntimeInfo {
                info: AudioDeviceInfo {
                    id: id.clone(),
                    device_instance_id: "original-instance".into(),
                    name: "Synthetic output".into(),
                    device_type: cpal::DeviceType::Speaker,
                    description: cpal::DeviceDescriptionBuilder::new("Synthetic output")
                        .device_type(cpal::DeviceType::Speaker)
                        .direction(cpal::DeviceDirection::Output)
                        .build(),
                    supported_output_configs: None,
                    default_output_config: None,
                    direct_capable: false,
                    supports_exclusive: false,
                    volume_settings: lianyin_share::structs::audio_format::VolumeSettings {
                        level_volume: 1.0,
                        system_volume: 1.0,
                        muted: false,
                    },
                },
                occupancy: DeviceOccupancy::Free,
                cpal_device: None,
                output_route: OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids("test", &id)),
                local_device: Some(actor.clone()),
                local_device_handle: Some(handle.into()),
            },
        );
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            manager.clone(),
            DeviceManagerMessage::MarkDeviceError {
                device_id: id.clone(),
                error: "output failed".into(),
            },
            &mut state,
        )
        .await
        .unwrap();
        assert!(receiver.try_recv().is_err());
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        DeviceManager::finish_local_runtime_errors(&mut state).await;
        let event = tokio::time::timeout(std::time::Duration::from_secs(1), receiver.recv()).await;
        let retained = state.devices[&id].local_device_handle.is_some();
        let original = state.devices[&id].info.device_instance_id.clone();
        DeviceManager::finish_local_runtime_errors(&mut state).await;
        let duplicate = receiver.try_recv().is_ok();
        release.send(()).unwrap();
        actor
            .get_cell()
            .wait(Some(std::time::Duration::from_secs(1)))
            .await
            .unwrap();
        DeviceManager::finish_local_runtime_errors(&mut state).await;
        let runtime_cleared =
            state.devices[&id].local_device.is_none() && state.devices[&id].local_device_handle.is_none();
        manager.stop(None);
        manager_join.await.unwrap();
        zone_manager.stop(None);
        zone_join.await.unwrap();
        assert!(
            matches!(event, Ok(Some(OutputRouteDeliveryEvent::Removed(ref removed)))
            if matches!(removed.as_slice(), [(device, DeviceLostReason::LocalRuntimeError(_))] if device == &id)),
            "a present physical device must report its failed exit within the original budget"
        );
        assert!(
            retained && original == "original-instance",
            "failure notification is not termination proof"
        );
        assert!(
            !duplicate,
            "polling must not repeat an already reported pending failure"
        );
        assert!(runtime_cleared, "actual exit remains consumed by its original owner");
    }

    #[tokio::test(start_paused = true)]
    async fn route_lifecycle_exit_pending_keeps_proof_and_original_deadline() {
        let (release, stopped) = tokio::sync::oneshot::channel();
        let (actor, handle) = Actor::spawn(None, DelayedDefaultStop, stopped).await.unwrap();
        let mut join = Some(handle.into());
        assert!(!DeviceManager::request_and_consume_local_exit(Some(actor.clone()), &mut join, "route change").await);
        assert!(
            !join.as_ref().unwrap().overdue(),
            "starting retirement is not a timeout"
        );
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        assert!(!DeviceManager::request_and_consume_local_exit(Some(actor), &mut join, "repeat route change").await);
        assert!(
            join.as_ref().unwrap().overdue(),
            "repeated notifications must not restart the deadline"
        );
        release.send(()).unwrap();
        join.take().unwrap().await.unwrap();
    }

    #[tokio::test]
    async fn route_lifecycle_exit_stale_termination_preserves_replacement() {
        let (manager, manager_handle) = Actor::spawn(None, NoopDeviceManagerActor, ()).await.unwrap();
        let (old, old_handle) = Actor::spawn(None, PhysicalRemovalLocalDeviceActor, ()).await.unwrap();
        let (current, current_handle) = Actor::spawn(None, PhysicalRemovalLocalDeviceActor, ()).await.unwrap();
        let mut state = test_state(Some("test-default"), Some("current-projection"));
        state.default_local_device = Some(current.clone());
        state.default_local_device_handle = Some(current_handle.into());
        old.stop(None);
        old_handle.await.unwrap();
        <DeviceManager as Actor>::handle_supervisor_evt(
            &DeviceManager,
            manager.clone(),
            ractor::SupervisionEvent::ActorTerminated(old.get_cell(), None, None),
            &mut state,
        )
        .await
        .unwrap();
        assert_eq!(state.default_route_admission, DefaultRouteAdmission::Ready);
        assert_eq!(state.default_local_device.as_ref().unwrap().get_id(), current.get_id());
        assert!(
            state
                .default_local_device_handle
                .as_ref()
                .unwrap()
                .stop_started
                .is_none()
        );
        current.stop(None);
        state.default_local_device_handle.take().unwrap().await.unwrap();
        manager.stop(None);
        manager_handle.await.unwrap();
    }

    fn test_state(default_device_id: Option<&str>, projection_instance_id: Option<&str>) -> DeviceManagerState {
        DeviceManagerState {
            file_feeds: Default::default(),
            local_audio_session: None,
            default_activation: None,
            #[cfg(test)]
            test_default_activation: None,
            output_route_policies: Default::default(),
            enumeration_ready: false,
            share_intent_ready: false,
            committed_local_snapshot: None,
            ready_notification_pending: false,
            devices: HashMap::new(),
            pending_physical_terminations: HashMap::new(),
            default_device_id: default_device_id.map(ToOwned::to_owned),
            default_cpal_device: None,
            #[cfg(feature = "sync-kernel")]
            default_output_route: None,
            #[cfg(feature = "sync-kernel")]
            default_rebuild_generation: None,
            #[cfg(feature = "sync-kernel")]
            output_route_failure_delivery_outbox: Default::default(),
            default_replacement_replies: Vec::new(),
            default_route_admission: if default_device_id.is_some() {
                DefaultRouteAdmission::Ready
            } else {
                DefaultRouteAdmission::Unavailable
            },
            host: cpal::default_host(),
            emit_sender: None,
            default_local_device: None,
            default_local_device_handle: None,
            #[cfg(feature = "sync-kernel")]
            default_local_device_route_generation: None,
            default_projection_instance_id: projection_instance_id.map(ToOwned::to_owned),
            default_occupancy: DeviceOccupancy::OccupiedSelf,
            default_route_holder_zone_id: None,
            device_users: HashMap::new(),
            precise_output_reservations: HashMap::new(),
            pending_precise_attaches: HashMap::new(),
            zone_manager: None,
            remote_devices: HashMap::new(),
            remote_snapshot_cursors: HashMap::<EndpointId, _>::new(),
            prepared_default_output_cursors: HashMap::new(),
            remote_recovery_generations: HashMap::new(),
            remote_enumerate_eligibility: HashMap::new(),
            remote_control_eligibility: HashMap::new(),
            remote_runtime_admission: HashMap::new(),
            remote_permission_authority_stamps: HashMap::new(),
            remote_proxies: HashMap::new(),
            remote_established_sessions: HashMap::new(),
            remote_relation_convergence: HashMap::new(),
            remote_relation_quarantine: std::collections::HashSet::new(),
            remote_relation_wake_revisions: HashMap::new(),
            remote_relation_request_generation_watermarks: HashMap::new(),
            remote_relation_mutation_leases: HashMap::new(),
            remote_proxy_incarnation_watermarks: HashMap::new(),
            remote_release_failures: HashMap::new(),
            endpoint_server: None,
            relay_store: None,
            device_access_coordinator: None,
            device_runtime_cleanup_retry_sender: None,
            actor_instance_counter: 0,
            default_local_device_instance_id: None,
        }
    }

    // Registered non-default heavy route-contract coverage uses production
    // `sync-kernel`; see testing-t3-inventory.md for its selector.
    #[cfg(feature = "sync-kernel")]
    #[test]
    fn t2_heavy_sync_gate0_route_contract_non_ready_default_is_absent_from_committed_snapshot() {
        for admission in [
            DefaultRouteAdmission::Rebuilding,
            DefaultRouteAdmission::BlockedTermination,
            DefaultRouteAdmission::Unavailable,
        ] {
            let mut state = test_state(Some("aaudio:-1"), Some("stale-projection"));
            state.default_route_admission = admission;

            let snapshot = DeviceManager::build_committed_local_snapshot(&state);

            assert!(
                snapshot.default_projection.default_device.is_none(),
                "{admission:?} must not publish a default display device"
            );
            assert!(
                snapshot.default_projection.projection_instance_id.is_none(),
                "{admission:?} must not publish a projection instance"
            );
            assert!(
                snapshot.default_projection.occupancy_device_id.is_none(),
                "{admission:?} must not publish an occupancy target"
            );
            assert!(
                snapshot.default_projection.current_holder_zone_id.is_none(),
                "{admission:?} must not publish a holder"
            );
        }
    }

    #[test]
    fn default_output_handle_uses_matching_endpoint_only_on_windows() {
        let descriptor = super::EnumeratedDefaultOutput {
            id: "current-default-endpoint".to_string(),
            cpal_device: "logical-default-handle",
            #[cfg(feature = "sync-kernel")]
            canonical_identity: crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity::from_authoritative_ids(
                "test-host", "current-default-endpoint",
            ),
        };
        let physical_devices = HashMap::from([
            ("current-default-endpoint", "matching-physical-handle"),
            ("other-endpoint", "other-physical-handle"),
        ]);
        assert_eq!(
            DeviceManager::default_output_device_from_descriptor(true, &descriptor, |id| {
                physical_devices.get(id).copied()
            }),
            Some("matching-physical-handle")
        );
        assert_eq!(
            DeviceManager::default_output_device_from_descriptor(true, &descriptor, |_| None),
            None
        );
        assert_eq!(
            DeviceManager::default_output_device_from_descriptor(false, &descriptor, |_| {
                panic!("other platforms must retain the explicit default handle")
            }),
            Some("logical-default-handle")
        );
    }

    #[cfg(feature = "sync-kernel")]
    #[test]
    fn t2_heavy_sync_gate0_route_contract_uses_explicit_default_handle_without_physical_mapping() {
        use crate::music_player::actors::device_manager::enumerate::EnumeratedDefaultOutput;

        let physical_devices = HashMap::new();
        let descriptor = EnumeratedDefaultOutput {
            id: "aaudio:-1".to_string(),
            cpal_device: "explicit-default-handle",
            canonical_identity: CanonicalOutputIdentity::from_authoritative_ids("AAudio", "aaudio:-1"),
        };
        let route = DeviceManager::default_output_route_from_descriptor_for_platform(
            true,
            &descriptor,
            &physical_devices,
            None,
        )
        .expect("Android logical default must not require a physical runtime");
        let inputs = DeviceManager::admitted_default_actor_inputs(
            DefaultRouteAdmission::Ready,
            Some(&descriptor.cpal_device),
            Some(&route),
        );

        assert!(physical_devices.is_empty());
        let (handle, admitted_route) = inputs.expect("explicit handle and logical route");
        assert_eq!(handle, "explicit-default-handle");
        assert!(std::sync::Arc::ptr_eq(&route, &admitted_route));
        let route = route.lock().expect("route");
        assert_eq!(route.identity().host_backend(), "AAudio");
        assert_eq!(route.identity().device_id(), "aaudio:-1");
    }

    #[tokio::test]
    async fn output_route_ux_same_id_notification_wakes_remote_without_lifting_restriction() {
        let (manager, join) = Actor::spawn(None, NoopDeviceManagerActor, ()).await.unwrap();
        let mut state = test_state(None, Some("same"));
        state.default_route_admission = DefaultRouteAdmission::Ready;
        state.share_intent_ready = true;
        state.committed_local_snapshot = Some(DeviceManager::build_committed_local_snapshot(&state));
        let policy = state
            .output_route_policies
            .entry(DEFAULT_DEVICE_ID.to_owned())
            .or_default()
            .clone();
        policy.lock().unwrap().headphones_disconnected();

        for (trigger, publish) in [
            (DeviceRefreshTrigger::Poll, false),
            (DeviceRefreshTrigger::TopologyNotified, true),
        ] {
            DeviceManager::refresh_devices_with_enumerators(
                &mut state,
                &manager,
                trigger,
                |_| Ok(HashMap::new()),
                |_| Ok(None),
            )
            .await;
            // No endpoint server is attached. A real remote wake must be retained for it.
            assert_eq!(state.ready_notification_pending, publish);
        }
        assert!(policy.lock().unwrap().snapshot().headphones_disconnected);
        manager.stop(None);
        join.await.unwrap();
    }

    #[test]
    fn android_topology_notification_rebuilds_when_descriptor_and_physical_map_are_unchanged() {
        assert!(DeviceManager::should_rebuild_default_route(
            true,
            DeviceRefreshTrigger::TopologyNotified,
            false,
            DefaultRouteAdmission::Ready,
        ));
    }

    #[test]
    fn android_poll_does_not_rebuild_logical_default_route_from_inventory_changes() {
        assert!(!DeviceManager::should_rebuild_default_route(
            true,
            DeviceRefreshTrigger::Poll,
            false,
            DefaultRouteAdmission::Ready,
        ));
    }

    #[test]
    fn desktop_poll_recovers_an_unavailable_default_without_an_id_change() {
        assert!(DeviceManager::should_rebuild_default_route(
            false,
            DeviceRefreshTrigger::Poll,
            false,
            DefaultRouteAdmission::Unavailable,
        ));
    }

    #[test]
    fn desktop_default_switch_without_alias_actor_does_not_advance_active_physical_route() {
        assert!(!DeviceManager::should_track_default_generation(
            false, false, false, false,
        ));
        assert!(DeviceManager::should_track_default_generation(
            false, true, false, false,
        ));
    }

    #[cfg(feature = "sync-kernel")]
    #[tokio::test]
    async fn output_route_failure_retries_when_zone_manager_registers_after_initial_delivery() {
        use crate::music_player::actors::local_device::output_slot::OutputRouteOwner;
        use crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity;
        use sendspin::audio::{RendererOwner, RendererQueueLimits};

        let mut state = test_state(None, None);
        let route = OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids(
            "test",
            "late-zone-manager-output",
        ));
        state.default_output_route = Some(route.clone());
        let output_scope = RendererOutputScope::local_precise(
            "late-zone".to_string(),
            crate::music_player::types::ZoneLifetimeId::new(),
            "device-a".to_string(),
            "late-zone-manager-output".to_string(),
            crate::music_player::types::StreamExecutionTuple::new(uuid::Uuid::now_v7(), 1, 1),
        );
        let renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).expect("renderer limits"));
        let generation = {
            let mut owner = route.lock().expect("output route owner");
            owner
                .try_acquire_scoped(output_scope.clone(), renderer.mint_scope().expect("renderer scope"))
                .expect("acquire exact output binding");
            let generation = owner.generation();
            owner.begin_route_invalidation().expect("begin route invalidation");
            owner
                .mark_route_teardown_unproven(generation)
                .expect("commit route-local proof gap before DeviceManager retry");
            generation
        };

        let (device_manager, device_manager_handle) = Actor::spawn(None, NoopDeviceManagerActor, ())
            .await
            .expect("spawn noop DeviceManager ref");
        let (notification_tx, mut notification_rx) = tokio::sync::mpsc::unbounded_channel();
        let (zone_manager, zone_manager_handle) =
            Actor::spawn(None, OutputRouteFailureRecordingZoneManager, notification_tx)
                .await
                .expect("spawn recording ZoneManager");
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::SetZoneManager {
                zone_manager: zone_manager.clone(),
            },
            &mut state,
        )
        .await
        .expect("register late ZoneManager");

        let delivered = tokio::time::timeout(std::time::Duration::from_millis(100), notification_rx.recv())
            .await
            .expect("pending fatal delivery should be retried at ZoneManager registration")
            .expect("recording ZoneManager should remain alive");
        let OutputRouteDeliveryEvent::Delivery(delivered) = delivered else {
            panic!("fatal delivery must precede any replacement-added event");
        };
        let ZoneOutputRouteDeliveryPayload::Fatal(notification) = &delivered.payload else {
            panic!("first delivery must be fatal");
        };
        assert_eq!(notification.output_scope, output_scope);
        assert_eq!(notification.route_generation, generation.get());
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::OutputRouteDeliveryAcknowledged(ZoneOutputRouteDeliveryEnvelope {
                delivery: delivered,
                zone_incarnation_id: ZoneIncarnationId::new(),
            }),
            &mut state,
        )
        .await
        .expect("acknowledge exact fatal delivery");
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::RetryOutputRouteFailureDeliveries,
            &mut state,
        )
        .await
        .expect("retry after exact acknowledgement");
        zone_manager
            .stop_and_wait(None, Some(std::time::Duration::from_secs(1)))
            .await
            .expect("stop recording ZoneManager after retry barrier");
        zone_manager_handle
            .await
            .expect("join recording ZoneManager after retry barrier");
        assert!(
            matches!(
                notification_rx.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
            ),
            "acknowledged exact fatal must be removed from the derived delivery queue"
        );

        device_manager
            .stop_and_wait(None, Some(std::time::Duration::from_secs(1)))
            .await
            .expect("stop noop DeviceManager");
        device_manager_handle.await.expect("join noop DeviceManager");
    }

    #[cfg(feature = "sync-kernel")]
    #[tokio::test]
    async fn route_lifecycle_recovery_ready_rotation_preserves_original_failure_delivery() {
        ready_rotation_preserves_original_failure_delivery(false).await;
    }

    #[cfg(feature = "sync-kernel")]
    #[tokio::test]
    async fn route_lifecycle_recovery_granted_ready_rotation_keeps_new_delivery_until_ack() {
        ready_rotation_preserves_original_failure_delivery(true).await;
    }

    #[cfg(feature = "sync-kernel")]
    async fn ready_rotation_preserves_original_failure_delivery(granted_before_rotation: bool) {
        use crate::music_player::actors::local_device::output_slot::OutputRouteOwner;
        use crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity;
        use sendspin::audio::{RendererOwner, RendererQueueLimits};

        let mut state = test_state(Some(DEFAULT_DEVICE_ID), Some("projection-new"));
        let identity = CanonicalOutputIdentity::from_authoritative_ids("test", "durable-outbox-output");
        let old_route = OutputRouteOwner::shared(identity.clone());
        state.default_output_route = Some(old_route.clone());
        let output_scope = RendererOutputScope::local_precise(
            "late-zone".to_string(),
            crate::music_player::types::ZoneLifetimeId::new(),
            DEFAULT_DEVICE_ID.to_string(),
            DEFAULT_DEVICE_ID.to_string(),
            crate::music_player::types::StreamExecutionTuple::new(uuid::Uuid::now_v7(), 1, 1),
        );
        let renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).expect("renderer limits"));
        let player_scope = renderer.mint_scope().expect("renderer scope");
        let (generation, binding) = {
            let mut owner = old_route.lock().expect("old output route owner");
            let binding = owner
                .try_acquire_scoped(output_scope.clone(), player_scope)
                .expect("acquire exact output binding");
            let generation = owner.generation();
            owner.begin_route_invalidation().expect("begin route invalidation");
            (generation, binding)
        };
        let (device_manager, device_manager_handle) = Actor::spawn(None, NoopDeviceManagerActor, ())
            .await
            .expect("spawn noop DeviceManager ref");
        DeviceManager::commit_and_fan_out_teardown_unproven(&mut state, &device_manager, &old_route, generation);

        {
            let mut owner = old_route.lock().expect("old output route owner");
            owner
                .record_final_ack_state_for_test(&binding)
                .expect("advance hermetic terminal proof state");
            owner.release(&binding).expect("release exact terminal binding");
            owner
                .finish_route_invalidation(identity.clone())
                .expect("finish old fatal generation");
        }
        state.default_output_route = Some(OutputRouteOwner::shared(identity));
        let fenced = DeviceManager::record_output_route_ready_edge(&mut state, DEFAULT_DEVICE_ID)
            .expect("replacement route is Ready");
        assert!(fenced.contains(&output_scope.zone_lifetime_id));

        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let (zone_manager, zone_manager_handle) = Actor::spawn(None, OutputRouteFailureRecordingZoneManager, event_tx)
            .await
            .expect("spawn recording ZoneManager");
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::SetZoneManager {
                zone_manager: zone_manager.clone(),
            },
            &mut state,
        )
        .await
        .expect("register late ZoneManager");

        let first = tokio::time::timeout(std::time::Duration::from_millis(100), event_rx.recv())
            .await
            .expect("durable outbox must retry the fatal after owner replacement")
            .expect("recording ZoneManager should remain alive");
        let OutputRouteDeliveryEvent::Delivery(delivered) = first else {
            panic!("fatal delivery must precede the withheld Ready edge");
        };
        let ZoneOutputRouteDeliveryPayload::Fatal(notification) = &delivered.payload else {
            panic!("first delivery must be fatal");
        };
        assert_eq!(notification.output_scope, output_scope);
        assert_eq!(notification.route_generation, generation.get());

        let mut wrong = delivered.clone();
        wrong.epoch = crate::music_player::types::ZoneDeliveryEpoch::new();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::OutputRouteDeliveryAcknowledged(ZoneOutputRouteDeliveryEnvelope {
                delivery: wrong,
                zone_incarnation_id: ZoneIncarnationId::new(),
            }),
            &mut state,
        )
        .await
        .expect("ignore wrong exact acknowledgement");
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::OutputRouteDeliveryAcknowledged(ZoneOutputRouteDeliveryEnvelope {
                delivery: delivered.clone(),
                zone_incarnation_id: ZoneIncarnationId::new(),
            }),
            &mut state,
        )
        .await
        .expect("acknowledge durable exact fatal delivery");

        let second = tokio::time::timeout(std::time::Duration::from_millis(100), event_rx.recv())
            .await
            .expect("acknowledgement must release the withheld Ready edge")
            .expect("recording ZoneManager should remain alive");
        let OutputRouteDeliveryEvent::Delivery(ready) = second else {
            panic!("the withheld Ready edge must follow the acknowledged fatal");
        };
        let ZoneOutputRouteDeliveryPayload::Ready {
            device_id,
            covered_failure_epochs,
            ..
        } = &ready.payload
        else {
            panic!("second delivery must be targeted Ready");
        };
        assert_eq!(device_id, DEFAULT_DEVICE_ID);
        assert_eq!(covered_failure_epochs, &vec![delivered.epoch]);

        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::RetryOutputRouteFailureDeliveries,
            &mut state,
        )
        .await
        .expect("retry unacknowledged Ready delivery");
        let retried = tokio::time::timeout(std::time::Duration::from_millis(100), event_rx.recv())
            .await
            .expect("ZoneManager mailbox acceptance must not complete Ready delivery")
            .expect("recording ZoneManager should remain alive");
        let OutputRouteDeliveryEvent::Delivery(retried_ready) = retried else {
            panic!("retry must retain the withheld Ready delivery, not replay the acknowledged fatal");
        };
        assert_eq!(retried_ready, ready);

        let ready_envelope = ZoneOutputRouteDeliveryEnvelope {
            delivery: ready,
            zone_incarnation_id: ZoneIncarnationId::new(),
        };
        if granted_before_rotation {
            <DeviceManager as Actor>::handle(
                &DeviceManager,
                device_manager.clone(),
                DeviceManagerMessage::OutputRouteReadyPrepared(ready_envelope.clone()),
                &mut state,
            )
            .await
            .expect("grant before route rotation");
            let granted = tokio::time::timeout(std::time::Duration::from_secs(1), event_rx.recv())
                .await
                .expect("grant reaches ZoneManager")
                .expect("recording ZoneManager alive");
            assert!(matches!(granted, OutputRouteDeliveryEvent::Granted(envelope) if envelope == ready_envelope));
        }
        // Prepared from the first replacement is delayed until another
        // default route exists. Reuse the real availability notification edge.
        state.default_output_route = Some(OutputRouteOwner::shared(
            CanonicalOutputIdentity::from_authoritative_ids("test", "durable-outbox-output"),
        ));
        state.default_projection_instance_id = Some("projection-after-rotation".into());
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::OutputRouteReadyPrepared(ready_envelope.clone()),
            &mut state,
        )
        .await
        .expect("stale Prepared is rejected");
        assert_eq!(
            !state
                .output_route_failure_delivery_outbox
                .granted_ready_epochs
                .contains(&ready_envelope.delivery.epoch),
            !granted_before_rotation,
        );
        DeviceManager::notify_default_route_reconcile(
            &mut state,
            super::super::DefaultRouteReconcileAction {
                add_runtime_route: true,
                ..Default::default()
            },
        )
        .await;
        assert!(matches!(event_rx.recv().await, Some(OutputRouteDeliveryEvent::Added)));
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::RetryOutputRouteFailureDeliveries,
            &mut state,
        )
        .await
        .expect("retry the current Ready edge");
        let Some(OutputRouteDeliveryEvent::Delivery(current_ready)) = event_rx.recv().await else {
            panic!("current route must retain the acknowledged original Fatal opportunity");
        };
        assert_ne!(current_ready.epoch, ready_envelope.delivery.epoch);
        let ZoneOutputRouteDeliveryPayload::Ready {
            covered_failure_epochs, ..
        } = &current_ready.payload
        else {
            panic!("current delivery must be Ready");
        };
        assert_eq!(covered_failure_epochs, &vec![delivered.epoch]);
        if granted_before_rotation {
            <DeviceManager as Actor>::handle(
                &DeviceManager,
                device_manager.clone(),
                DeviceManagerMessage::OutputRouteDeliveryAcknowledged(ready_envelope.clone()),
                &mut state,
            )
            .await
            .expect("late ACK of discarded grant cannot consume the current delivery");
            assert!(
                state
                    .output_route_failure_delivery_outbox
                    .pending_deliveries
                    .iter()
                    .any(|delivery| delivery.epoch == current_ready.epoch)
            );
            assert!(
                !state
                    .output_route_failure_delivery_outbox
                    .acknowledged_fatal_fences
                    .is_empty()
            );
        }
        let ready_envelope = ZoneOutputRouteDeliveryEnvelope {
            delivery: current_ready,
            zone_incarnation_id: ready_envelope.zone_incarnation_id,
        };
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::OutputRouteReadyPrepared(ready_envelope.clone()),
            &mut state,
        )
        .await
        .expect("revalidate targeted Ready before Zone commit");
        let Some(OutputRouteDeliveryEvent::Granted(granted)) = event_rx.recv().await else {
            panic!("current Prepared must reach the existing commit-grant path");
        };
        assert_eq!(granted, ready_envelope);

        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::OutputRouteDeliveryAcknowledged(ready_envelope),
            &mut state,
        )
        .await
        .expect("acknowledge targeted Ready");
        assert!(state.output_route_failure_delivery_outbox.pending_deliveries.is_empty());
        assert!(
            state
                .output_route_failure_delivery_outbox
                .acknowledged_fatal_fences
                .is_empty()
        );

        device_manager
            .stop_and_wait(None, Some(std::time::Duration::from_secs(1)))
            .await
            .expect("stop noop DeviceManager");
        zone_manager
            .stop_and_wait(None, Some(std::time::Duration::from_secs(1)))
            .await
            .expect("stop recording ZoneManager");
        device_manager_handle.await.expect("join noop DeviceManager");
        zone_manager_handle.await.expect("join recording ZoneManager");
    }

    #[cfg(feature = "sync-kernel")]
    #[test]
    fn output_route_delivery_termination_releases_only_its_zone_lifetime_fence() {
        let mut state = test_state(Some(DEFAULT_DEVICE_ID), None);
        let notification = |zone_id: &str, zone_lifetime_id, attempt_id| OutputRouteFailureNotification {
            output_scope: RendererOutputScope::local_precise(
                zone_id.to_string(),
                zone_lifetime_id,
                DEFAULT_DEVICE_ID.to_string(),
                DEFAULT_DEVICE_ID.to_string(),
                crate::music_player::types::StreamExecutionTuple::new(attempt_id, 1, 1),
            ),
            route_generation: 1,
            lease_id: 1,
            reason: crate::music_player::types::OutputRouteFailureReason::TeardownUnproven,
        };
        let lifetime_a = crate::music_player::types::ZoneLifetimeId::new();
        let lifetime_b = crate::music_player::types::ZoneLifetimeId::new();
        for (zone_id, lifetime) in [("zone-a", lifetime_a), ("zone-b", lifetime_b)] {
            state
                .output_route_failure_delivery_outbox
                .pending_deliveries
                .push(PendingZoneOutputRouteDelivery {
                    epoch: crate::music_player::types::ZoneDeliveryEpoch::new(),
                    zone_id: zone_id.to_string(),
                    zone_lifetime_id: lifetime,
                    payload: ZoneOutputRouteDeliveryPayload::Fatal(notification(
                        zone_id,
                        lifetime,
                        uuid::Uuid::now_v7(),
                    )),
                });
        }

        DeviceManager::terminate_output_route_deliveries(
            &mut state,
            crate::music_player::types::ZoneOutputRouteDeliveryTermination {
                zone_id: "zone-a".to_string(),
                zone_lifetime_id: lifetime_a,
                zone_incarnation_id: ZoneIncarnationId::new(),
            },
        );
        assert_eq!(
            state
                .output_route_failure_delivery_outbox
                .pending_deliveries
                .iter()
                .map(|pending| pending.zone_id.as_str())
                .collect::<Vec<_>>(),
            vec!["zone-b"]
        );
    }

    #[cfg(feature = "sync-kernel")]
    #[test]
    fn t2_heavy_sync_gate0_route_contract_unrelated_physical_timeout_does_not_block_dedicated_default() {
        let default_route =
            OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids("AAudio", "aaudio:-1"));
        let unrelated_physical_route =
            OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids("AAudio", "aaudio:42"));

        assert!(!DeviceManager::physical_termination_blocks_default_rebuild(
            true,
            Some(&default_route),
            Some(&unrelated_physical_route),
        ));
        assert!(DeviceManager::physical_termination_blocks_default_rebuild(
            true,
            Some(&default_route),
            Some(&default_route),
        ));
    }

    #[cfg(feature = "sync-kernel")]
    #[tokio::test]
    async fn t2_heavy_sync_gate0_route_contract_pending_physical_termination_is_not_visible_or_readmitted() {
        let device_id = "aaudio:42".to_string();
        let stale_user = DeviceUser::Zone("zone-stale".to_string());
        let mut state = test_state(Some("aaudio:-1"), Some("projection-current"));
        let output_route =
            OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids("AAudio", &device_id));
        let route_generation = output_route.lock().expect("route").generation();
        state.pending_physical_terminations.insert(
            device_id.clone(),
            super::super::PendingPhysicalTermination {
                actor_id: None,
                output_route,
                route_generation,
                local_device_handle: None,
                missing_join_proof: true,
            },
        );
        state
            .device_users
            .entry(device_id.clone())
            .or_default()
            .insert(stale_user.clone());

        let snapshot = DeviceManager::build_committed_local_snapshot(&state);
        assert!(snapshot.devices.is_empty());
        assert!(!state.devices.contains_key(&device_id));
        assert!(state.pending_physical_terminations.contains_key(&device_id));
        assert!(!DeviceManager::physical_runtime_admission_available(&state, &device_id));

        let (device_manager, device_manager_handle) = Actor::spawn(None, NoopDeviceManagerActor, ())
            .await
            .expect("spawn noop device manager");
        let (available_tx, available_rx) = tokio::sync::oneshot::channel();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::CheckDeviceAvailable {
                device_id: device_id.clone(),
                requesting_zone_id: "zone-stale".to_string(),
                reply: ractor::RpcReplyPort::from(available_tx),
            },
            &mut state,
        )
        .await
        .expect("check tombstoned device availability");
        assert!(!available_rx.await.expect("availability reply"));

        let (acquire_tx, acquire_rx) = tokio::sync::oneshot::channel();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::TryAcquireForUser {
                device_id: device_id.clone(),
                user: stale_user.clone(),
                reply: ractor::RpcReplyPort::from(acquire_tx),
            },
            &mut state,
        )
        .await
        .expect("try acquire tombstoned device");
        assert!(acquire_rx.await.expect("acquire reply").is_err());

        device_manager.stop(None);
        device_manager_handle.await.expect("join noop device manager");
        assert!(
            state
                .device_users
                .get(&device_id)
                .is_some_and(|users| users.contains(&stale_user))
        );
    }

    #[tokio::test]
    async fn remote_session_release_physical_removal_join_cleans_preexisting_remote_session() {
        #[cfg(feature = "sync-kernel")]
        #[cfg(feature = "sync-kernel")]
        let device_id = "physical-removal-session-device".to_string();
        let session_id = "physical-removal-session".to_string();
        let endpoint_id = SecretKey::generate().public();
        let user = DeviceUser::RemoteSession {
            endpoint_id,
            session_id: session_id.clone(),
        };
        let coordinator = Arc::new(DeviceAccessCoordinator::new());
        let (local_device, local_device_handle) = Actor::spawn(None, PhysicalRemovalLocalDeviceActor, ())
            .await
            .expect("spawn physical removal local device");
        coordinator.device_sessions.lock().await.insert(
            session_id.clone(),
            DeviceSession {
                instance: Arc::new(()),
                file: None,
                #[cfg(not(feature = "local-preview"))]
                initiator_run_nonce: [0x73; 32],
                settings: None,
                endpoint_id,
                session_auth_epoch: 0,
                state: DeviceSessionState::Active,
                device: local_device.clone(),
                device_id: device_id.clone(),
                device_instance_id: Some("physical-instance".to_string()),
                created_at: Instant::now(),
                last_active: Instant::now(),

                stream_id: None,
                generation: None,
                participant_epoch: None,
                transport_metadata: None,
                #[cfg(not(feature = "local-preview"))]
                retired_streams: Default::default(),
                binding_revision: 0,
                pcm_stream: None,
                actor_instance_id: 1,
            },
        );

        let mut state = test_state(Some("aaudio:-1"), Some("projection-current"));
        state.device_access_coordinator = Some(coordinator.clone());
        state
            .device_users
            .entry(device_id.clone())
            .or_default()
            .insert(user.clone());
        assert_eq!(
            coordinator
                .mark_sessions_releasing_for_physical_removal(&device_id)
                .await,
            1
        );
        local_device.drain().expect("fence physical removal actor");
        local_device.stop(Some("physical device removed".to_string()));
        #[cfg(feature = "sync-kernel")]
        let (output_route, route_generation) = {
            let route = OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids("test", &device_id));
            let generation = route.lock().expect("route lock").generation();
            route
                .lock()
                .expect("route lock")
                .begin_route_invalidation()
                .expect("begin physical route invalidation");
            (route, generation)
        };
        state.pending_physical_terminations.insert(
            device_id.clone(),
            super::super::PendingPhysicalTermination {
                actor_id: Some(local_device.get_id()),
                #[cfg(feature = "sync-kernel")]
                output_route,
                #[cfg(feature = "sync-kernel")]
                route_generation,
                local_device_handle: Some(local_device_handle.into()),
                missing_join_proof: false,
            },
        );

        assert!(!DeviceManager::physical_runtime_admission_available(&state, &device_id));
        assert!(matches!(
            coordinator
                .device_sessions
                .lock()
                .await
                .get(&session_id)
                .map(|session| &session.state),
            Some(DeviceSessionState::Releasing {
                reason: SessionLifecycleReason::DeviceRemoved
            })
        ));
        assert!(
            state
                .device_users
                .get(&device_id)
                .is_some_and(|users| !users.is_empty())
        );

        let (device_manager, device_manager_handle) = Actor::spawn(None, NoopDeviceManagerActor, ())
            .await
            .expect("spawn noop device manager");
        let (acquire_tx, acquire_rx) = tokio::sync::oneshot::channel();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::TryAcquireForUser {
                device_id: device_id.clone(),
                user: user.clone(),
                reply: ractor::RpcReplyPort::from(acquire_tx),
            },
            &mut state,
        )
        .await
        .expect("reject acquire while physical termination is pending");
        assert!(acquire_rx.await.expect("acquire reply").is_err());
        device_manager.stop(None);
        device_manager_handle.await.expect("join noop device manager");

        assert!(matches!(
            coordinator
                .device_sessions
                .lock()
                .await
                .get(&session_id)
                .map(|session| &session.state),
            Some(DeviceSessionState::Releasing {
                reason: SessionLifecycleReason::DeviceRemoved
            })
        ));
        assert!(
            state
                .device_users
                .get(&device_id)
                .is_some_and(|users| users.contains(&user))
        );

        DeviceManager::reap_pending_physical_terminations(&mut state).await;

        assert!(!state.pending_physical_terminations.contains_key(&device_id));
        assert!(!coordinator.device_sessions.lock().await.contains_key(&session_id));
        assert!(!state.device_users.contains_key(&device_id));
    }

    #[tokio::test]
    async fn t2_heavy_sync_gate0_route_contract_default_remote_session_bypasses_physical_tombstone_gate() {
        let endpoint_id = SecretKey::generate().public();
        let user = DeviceUser::RemoteSession {
            endpoint_id,
            session_id: "session-default".to_string(),
        };
        let mut state = test_state(Some("aaudio:-1"), Some("projection-current"));
        state.default_occupancy = DeviceOccupancy::OccupiedOther {
            owner_endpoint: endpoint_id,
            owner_display_name: "remote owner".to_string(),
            claim_request_id: None,
            claimed_at_ms: None,
        };

        let (device_manager, device_manager_handle) = Actor::spawn(None, NoopDeviceManagerActor, ())
            .await
            .expect("spawn noop device manager");
        let (acquire_tx, acquire_rx) = tokio::sync::oneshot::channel();
        <DeviceManager as Actor>::handle(
            &DeviceManager,
            device_manager.clone(),
            DeviceManagerMessage::TryAcquireForUser {
                device_id: DEFAULT_DEVICE_ID.to_string(),
                user: user.clone(),
                reply: ractor::RpcReplyPort::from(acquire_tx),
            },
            &mut state,
        )
        .await
        .expect("try acquire default for remote session");
        assert!(acquire_rx.await.expect("acquire reply").is_ok());
        assert!(
            state
                .device_users
                .get(DEFAULT_DEVICE_ID)
                .is_some_and(|users| users.contains(&user))
        );

        device_manager.stop(None);
        device_manager_handle.await.expect("join noop device manager");
    }

    #[tokio::test]
    async fn android_default_refresh_reacquires_handle_only_after_join() {
        let events = std::sync::Arc::new(std::sync::Mutex::new(vec!["fenced"]));
        let stop_events = events.clone();
        let acquire_events = events.clone();

        let acquired = DeviceManager::after_proven_default_termination(
            || async move {
                stop_events.lock().expect("event log").push("stop_join_completed");
                true
            },
            || async move {
                acquire_events.lock().expect("event log").push("default_acquired");
                "new-default-handle"
            },
        )
        .await;
        events.lock().expect("event log").push("projection_ready");

        assert_eq!(acquired, Some("new-default-handle"));
        assert_eq!(
            *events.lock().expect("event log"),
            ["fenced", "stop_join_completed", "default_acquired", "projection_ready",]
        );
    }

    #[cfg(feature = "sync-kernel")]
    #[test]
    fn t2_heavy_sync_gate0_route_contract_timeout_fences_default_admission() {
        let mut state = test_state(Some("aaudio:-1"), Some("projection-old"));
        DeviceManager::fence_default_route_for_rebuild(&mut state);
        DeviceManager::block_default_route_on_unproved_termination(&mut state);

        assert!(!DeviceManager::is_device_available(
            &state,
            DEFAULT_DEVICE_ID,
            DEFAULT_ZONE_ID,
        ));
        assert!(state.default_projection_instance_id.is_none());
        assert!(
            DeviceManager::admitted_default_actor_inputs(
                state.default_route_admission,
                Some(&"old-handle"),
                Some(&"old-route"),
            )
            .is_none()
        );
        let (removed, added) =
            DeviceManager::build_device_update_delta(Vec::new(), Vec::new(), true, state.default_route_admission, None);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].0, DEFAULT_DEVICE_ID);
        assert!(matches!(
            &removed[0].1,
            crate::music_player::types::DeviceLostReason::DefaultSwitched
        ));
        assert!(added.is_empty());
    }

    #[tokio::test]
    async fn android_default_refresh_retry_waits_for_old_join_before_reacquire() {
        assert!(DeviceManager::should_rebuild_default_route(
            true,
            DeviceRefreshTrigger::Poll,
            false,
            DefaultRouteAdmission::BlockedTermination,
        ));

        let acquire_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let blocked_count = acquire_count.clone();
        let blocked = DeviceManager::after_proven_default_termination(
            || async { false },
            || async move {
                blocked_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
        )
        .await;
        assert!(blocked.is_none());
        assert_eq!(acquire_count.load(std::sync::atomic::Ordering::SeqCst), 0);

        let retry_count = acquire_count.clone();
        let retried = DeviceManager::after_proven_default_termination(
            || async { true },
            || async move {
                retry_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
        )
        .await;
        assert_eq!(retried, Some(()));
        assert_eq!(acquire_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[cfg(feature = "sync-kernel")]
    #[test]
    fn t2_heavy_sync_gate0_route_contract_advances_available_generation_once() {
        let identity = CanonicalOutputIdentity::from_authoritative_ids("AAudio", "aaudio:-1");
        let route = OutputRouteOwner::shared(identity.clone());
        let before = route.lock().expect("route").generation();

        assert!(DeviceManager::advance_default_generation_if_unchanged(&route, before,));
        assert!(DeviceManager::advance_default_generation_if_unchanged(&route, before,));
        assert_eq!(route.lock().expect("route").generation().get(), before.get() + 1);

        let retry_route = OutputRouteOwner::shared(identity);
        let mut retry_state = test_state(Some("aaudio:-1"), Some("projection-old"));
        retry_state.default_output_route = Some(retry_route.clone());
        DeviceManager::capture_default_rebuild_generation(&mut retry_state);
        let original = retry_state
            .default_rebuild_generation
            .expect("first fence stores old generation");
        let retry_identity = retry_route.lock().expect("route identity").identity().clone();
        retry_route
            .lock()
            .expect("route")
            .advance_available_generation(retry_identity)
            .expect("simulate finalizer generation advance");
        DeviceManager::capture_default_rebuild_generation(&mut retry_state);

        assert_eq!(retry_state.default_rebuild_generation, Some(original));
        assert!(DeviceManager::advance_default_generation_if_unchanged(
            &retry_route,
            original,
        ));
        assert_eq!(
            retry_route.lock().expect("route").generation().get(),
            original.get() + 1
        );
    }

    #[cfg(feature = "sync-kernel")]
    #[test]
    fn t2_heavy_sync_gate0_route_contract_actor_exit_requires_exact_finalization_proof() {
        let identity = CanonicalOutputIdentity::from_authoritative_ids("AAudio", "aaudio:-1");
        let route = OutputRouteOwner::shared(identity);
        let owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).expect("queue limits"));
        let scope = owner.mint_scope().expect("renderer scope");
        let binding = route.lock().expect("route").try_acquire(scope).expect("route lease");
        let before = binding.generation();

        assert!(
            !DeviceManager::advance_default_generation_if_unchanged(&route, before),
            "actor exit alone must not prove that the active lease was finalized"
        );

        let mut route_guard = route.lock().expect("route");
        route_guard.invalidate(&binding).expect("invalidate");
        route_guard
            .record_final_ack_state_for_test(&binding)
            .expect("record exact final acknowledgement");
        route_guard.release(&binding).expect("release exact lease");
        let identity = route_guard.identity().clone();
        route_guard.rotate(identity).expect("rotate released route");
        drop(route_guard);
        let _ = owner.teardown(scope);

        assert!(DeviceManager::advance_default_generation_if_unchanged(&route, before));
        assert_eq!(route.lock().expect("route").generation().get(), before.get() + 1);
    }

    #[cfg(feature = "sync-kernel")]
    #[test]
    fn t2_heavy_sync_gate0_route_contract_normal_fence_uses_current_generation_not_stale_tracker() {
        let identity = CanonicalOutputIdentity::from_authoritative_ids("AAudio", "aaudio:-1");
        let route = OutputRouteOwner::shared(identity.clone());
        let actor_spawn_generation = route.lock().expect("route").generation();
        let mut state = test_state(Some("aaudio:-1"), Some("projection-old"));
        state.default_output_route = Some(route.clone());
        state.default_local_device_route_generation =
            Some(std::sync::Arc::new(std::sync::Mutex::new(actor_spawn_generation)));
        route
            .lock()
            .expect("route")
            .advance_available_generation(identity)
            .expect("prior stream finalization");
        let current_generation = route.lock().expect("route").generation();

        DeviceManager::capture_default_rebuild_generation(&mut state);

        assert_ne!(current_generation, actor_spawn_generation);
        assert_eq!(state.default_rebuild_generation, Some(current_generation));
    }

    #[cfg(feature = "sync-kernel")]
    #[test]
    fn t2_heavy_sync_gate0_route_contract_finalized_old_lease_allows_newer_physical_lease() {
        let identity = CanonicalOutputIdentity::from_authoritative_ids("WASAPI", "physical-a");
        let route = OutputRouteOwner::shared(identity.clone());
        let old_owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).expect("queue limits"));
        let old_scope = old_owner.mint_scope().expect("old scope");
        let old_binding = route
            .lock()
            .expect("route")
            .try_acquire(old_scope)
            .expect("old default lease");
        let old_generation = old_binding.generation();
        {
            let mut route = route.lock().expect("route");
            route.invalidate(&old_binding).expect("invalidate old lease");
            route
                .record_final_ack_state_for_test(&old_binding)
                .expect("old final ack");
            route.release(&old_binding).expect("release old lease");
            route.rotate(identity).expect("rotate old generation");
        }
        let _ = old_owner.teardown(old_scope);

        let physical_owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).expect("queue limits"));
        let physical_scope = physical_owner.mint_scope().expect("physical scope");
        let physical_binding = route
            .lock()
            .expect("route")
            .try_acquire(physical_scope)
            .expect("newer physical lease");

        assert_ne!(physical_binding.generation(), old_generation);
        assert!(
            DeviceManager::advance_default_generation_if_unchanged(&route, old_generation),
            "newer active generation proves the old default lease finalized"
        );
    }

    #[test]
    fn android_default_local_actor_name_uses_projection_instance_id() {
        let mut state = test_state(Some("aaudio:-1"), Some("projection-1"));

        let actor_name = DeviceManager::default_local_device_actor_name(&mut state);

        assert_eq!(actor_name.as_deref(), Some("local_device_default_projection-1"));
    }

    #[test]
    fn android_default_local_actor_name_is_absent_without_default_route() {
        let mut state = test_state(None, Some("projection-stale"));

        let actor_name = DeviceManager::default_local_device_actor_name(&mut state);

        assert!(actor_name.is_none());
        assert!(state.default_projection_instance_id.is_none());
    }

    #[test]
    fn android_default_device_is_unavailable_without_projection() {
        let state = test_state(None, None);

        assert!(!DeviceManager::is_device_available(
            &state,
            DEFAULT_DEVICE_ID,
            "default"
        ));
    }

    #[test]
    fn android_default_projection_instance_rotates_when_default_actor_rebuilds() {
        let mut state = test_state(Some("aaudio:-1"), Some("projection-old"));

        let old_instance_id = state.default_projection_instance_id.clone();
        let old_actor_name = DeviceManager::default_local_device_actor_name(&mut state);
        DeviceManager::refresh_default_projection_instance(&mut state, true);
        let new_instance_id = state
            .default_projection_instance_id
            .clone()
            .expect("projection instance should exist");
        let new_actor_name = DeviceManager::default_local_device_actor_name(&mut state);

        assert_ne!(Some(new_instance_id), old_instance_id);
        assert_ne!(new_actor_name, old_actor_name);
    }

    #[test]
    fn android_default_projection_instance_is_invalidated_by_mark_device_error() {
        let mut state = test_state(Some("aaudio:-1"), Some("projection-old"));

        let old_instance_id = state.default_projection_instance_id.clone();
        let old_actor_name = DeviceManager::default_local_device_actor_name(&mut state);
        DeviceManager::invalidate_default_projection_after_error(&mut state);
        let new_actor_name = DeviceManager::default_local_device_actor_name(&mut state);

        assert!(state.default_projection_instance_id.is_none());
        assert!(old_instance_id.is_some());
        assert_ne!(new_actor_name, old_actor_name);
        assert_eq!(state.default_route_admission, DefaultRouteAdmission::Unavailable);
        assert!(state.default_local_device_handle.is_none());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn t3_requires_audio_device_device_manager_preserves_instance_id_across_plain_refresh() {
        let mut enumerated = super::super::enumerate::enumerate_physical_devices(&cpal::default_host())
            .expect("enumerate local output devices");
        let (device_id, first_runtime) = enumerated
            .drain()
            .next()
            .expect("expected at least one local output device for refresh merge test");

        let mut existing = DeviceManager::build_local_runtime_from_enumeration(first_runtime);
        existing.info.device_instance_id = "instance-old".to_string();

        let mut refreshed_map = super::super::enumerate::enumerate_physical_devices(&cpal::default_host())
            .expect("refresh local output devices");
        let refreshed = refreshed_map
            .remove(&device_id)
            .expect("expected refreshed runtime for merge test device");

        DeviceManager::merge_refreshed_local_runtime(&mut existing, refreshed, &device_id);

        assert_eq!(existing.info.device_instance_id, "instance-old");
    }

    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn t3_requires_audio_device_device_manager_refresh_preserves_instance_id() {
        let host = cpal::default_host();
        let enumerated =
            super::super::enumerate::enumerate_physical_devices(&host).expect("enumerate local output devices");
        let default_device_id = super::super::enumerate::enumerate_default_output(&host)
            .expect("enumerate default output")
            .map(|default| default.id);
        let device_id = enumerated
            .keys()
            .next()
            .cloned()
            .expect("expected at least one local output device for refresh entry test");
        let mut state = test_state(default_device_id.as_deref(), None);
        state.devices = enumerated
            .into_iter()
            .map(|(device_id, runtime)| (device_id, DeviceManager::build_local_runtime_from_enumeration(runtime)))
            .collect();
        let expected_instance_id = state
            .devices
            .get(&device_id)
            .expect("test device should exist")
            .info
            .device_instance_id
            .clone();

        let (device_manager, _) = Actor::spawn(None, NoopDeviceManagerActor, ())
            .await
            .expect("spawn noop device manager");

        DeviceManager::refresh_devices(&mut state, &device_manager, DeviceRefreshTrigger::Poll).await;

        let refreshed = state.devices.get(&device_id).expect("refreshed device should exist");
        assert_eq!(refreshed.info.device_instance_id, expected_instance_id);

        device_manager.stop(None);
    }
}
