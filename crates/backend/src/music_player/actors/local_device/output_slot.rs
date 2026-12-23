use crate::music_player::actors::device_manager::SharedOutputRoutePolicy;
use crate::music_player::types::DeviceManagerMessage;
use lianyin_share::structs::player_state::OutputRoutePolicySnapshot;
use sendspin::audio::{PlayerScope, TerminalAck};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::renderer_binding::{
    CanonicalOutputIdentity, OutputCallbackGate, OutputCallbackGateOwner, OutputLeaseId, RendererBinding,
    RouteGeneration,
};
use crate::music_player::types::{
    OutputRouteFailureNotification, OutputRouteFailureReason, RendererOutputScope, RendererOutputSource,
};

mod retirement;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoutePhase {
    Available,
    Invalidating,
    TeardownUnproven,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindingPhase {
    Active,
    Invalidated,
    TeardownUnproven,
    FinalAcknowledged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputInvalidationOwner {
    Binding,
    RouteBarrier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputReleaseDisposition {
    RotationRequired,
    NoRotation,
}

struct BindingRecord {
    renderer: Option<sendspin::audio::RendererOwner>,
    binding: RendererBinding,
    callback_gate_owner: OutputCallbackGateOwner,
    phase: BindingPhase,
    requires_legacy_rotation: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum OutputRouteError {
    #[error("output lease is already active")]
    LeaseUnavailable,
    #[error("renderer binding identity does not match the route")]
    IdentityMismatch,
    #[error("renderer binding generation is stale")]
    StaleGeneration,
    #[error("renderer binding lease is stale")]
    StaleLease,
    #[error("route must be invalidated before final acknowledgement")]
    NotInvalidated,
    #[error("stream/callback final acknowledgement is incomplete")]
    TerminalNotAcknowledged,
    #[error("lease can only be released after final acknowledgement")]
    ReleaseBeforeFinalAck,
    #[error("route can only rotate after exact lease release")]
    RotateBeforeRelease,
    #[error("route generation exhausted")]
    GenerationExhausted,
    #[error("output lease identifiers exhausted")]
    LeaseIdExhausted,
    #[error("unopened lease cancellation requires a no-resource acknowledgement")]
    InvalidUnopenedAck,
    #[error("scoped renderer bindings require exact release instead of route rotation")]
    ScopedBindingRequiresExactRelease,
}

pub(crate) struct OutputSlot {
    binding: RendererBinding,
}

impl OutputSlot {
    pub(crate) fn binding(&self) -> &RendererBinding {
        &self.binding
    }
}

pub(crate) struct OutputRouteOwner {
    #[cfg(test)]
    test_opened_device: Option<cpal::DeviceId>,
    policy: Option<SharedOutputRoutePolicy>,
    policy_owner: Option<(String, ractor::ActorRef<DeviceManagerMessage>)>,
    route_incarnation_id: uuid::Uuid,
    identity: CanonicalOutputIdentity,
    generation: RouteGeneration,
    next_lease_id: u64,
    bindings: HashMap<OutputLeaseId, BindingRecord>,
    frozen_binding_ids: HashSet<OutputLeaseId>,
    binding_failure_snapshot: HashMap<OutputLeaseId, OutputRouteFailureNotification>,
    route_failure_snapshot: Vec<OutputRouteFailureNotification>,
    phase: RoutePhase,
    legacy_release_pending_rotation: bool,
}

pub(crate) type SharedOutputRoute = Arc<std::sync::Mutex<OutputRouteOwner>>;

#[cfg(test)]
/// Hermetic seam for the route-owner state machine only. It does not create a
/// CPAL stream, execute its callback, or observe a real TerminalAck; Task C T3
/// owns that device-backed evidence.
pub(crate) struct InjectedOutputRouteLease {
    route: SharedOutputRoute,
    binding: RendererBinding,
    active: Arc<std::sync::atomic::AtomicBool>,
    invalidated: bool,
    complete: bool,
    fail_teardown: bool,
}

#[cfg(test)]
impl InjectedOutputRouteLease {
    pub(crate) fn acquire_scoped(
        route: SharedOutputRoute,
        output_scope: RendererOutputScope,
        scope: PlayerScope,
    ) -> Result<Self, OutputRouteError> {
        let binding = route.lock().unwrap().try_acquire_scoped(output_scope, scope)?;
        Ok(Self {
            route,
            binding,
            active: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            invalidated: false,
            complete: false,
            fail_teardown: false,
        })
    }

    pub(crate) fn active_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.active)
    }

    pub(crate) fn binding(&self) -> &RendererBinding {
        &self.binding
    }

    pub(crate) fn set_teardown_failure(&mut self, fail: bool) {
        self.fail_teardown = fail;
    }

    #[cfg(test)]
    pub(crate) fn publish_callback_current(&self) -> Result<(), OutputRouteError> {
        self.route.lock().unwrap().publish_callback_current(&self.binding)
    }

    pub(crate) fn teardown(&mut self) -> Result<(), OutputRouteError> {
        if self.complete {
            return Ok(());
        }
        if self.fail_teardown {
            let mut route = self.route.lock().unwrap();
            if !self.invalidated {
                route.invalidate(&self.binding)?;
                self.invalidated = true;
            }
            route.commit_binding_teardown_unproven(&self.binding)?;
            return Err(OutputRouteError::TerminalNotAcknowledged);
        }
        let identity = self.binding.identity().clone();
        let mut route = self.route.lock().unwrap();
        if !self.invalidated {
            route.invalidate(&self.binding)?;
            self.invalidated = true;
        }
        route.record_final_ack_state_for_test(&self.binding)?;
        let release = route.release(&self.binding)?;
        if release == OutputReleaseDisposition::RotationRequired {
            route.rotate(identity)?;
        }
        self.active.store(false, std::sync::atomic::Ordering::Release);
        self.complete = true;
        Ok(())
    }
}

impl OutputRouteOwner {
    pub(crate) fn shared(identity: CanonicalOutputIdentity) -> SharedOutputRoute {
        Arc::new(std::sync::Mutex::new(Self::new(identity)))
    }

    pub(crate) fn new(identity: CanonicalOutputIdentity) -> Self {
        Self {
            #[cfg(test)]
            test_opened_device: None,
            policy: None,
            policy_owner: None,
            route_incarnation_id: uuid::Uuid::now_v7(),
            identity,
            generation: RouteGeneration::INITIAL,
            next_lease_id: 1,
            bindings: HashMap::new(),
            frozen_binding_ids: HashSet::new(),
            binding_failure_snapshot: HashMap::new(),
            route_failure_snapshot: Vec::new(),
            phase: RoutePhase::Available,
            legacy_release_pending_rotation: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_opened_device(&mut self, device: cpal::DeviceId) {
        self.test_opened_device = Some(device);
    }

    #[cfg(test)]
    pub(crate) fn test_opened_observation(&self) -> sendspin::audio::OutputRouteObservation {
        self.test_opened_device.clone().map_or(
            sendspin::audio::OutputRouteObservation::Unknown,
            sendspin::audio::OutputRouteObservation::Device,
        )
    }

    pub(crate) fn configure_policy(
        &mut self,
        policy: SharedOutputRoutePolicy,
        device_id: String,
        owner: ractor::ActorRef<DeviceManagerMessage>,
    ) -> SharedOutputRoutePolicy {
        if let Some(current) = &self.policy
            && !Arc::ptr_eq(current, &policy)
        {
            let previous = policy
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot();
            current
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain_restriction(previous);
        }
        let policy = self.policy.get_or_insert(policy).clone();
        self.policy_owner = Some((device_id, owner));
        policy
    }

    pub(crate) fn policy_snapshot(&self) -> OutputRoutePolicySnapshot {
        self.policy
            .as_ref()
            .map(|policy| {
                policy
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .snapshot()
            })
            .unwrap_or_default()
    }

    pub(crate) fn has_output_bindings(&self) -> bool {
        !self.bindings.is_empty()
    }

    pub(crate) fn fence_output_bindings(&mut self) {
        let bindings: Vec<_> = self.bindings.values().map(|record| record.binding.clone()).collect();
        for binding in bindings {
            if let Some(renderer) = self
                .bindings
                .get(&binding.lease_id())
                .and_then(|record| record.renderer.as_ref())
            {
                renderer.close(binding.scope());
            }
            let _ = self.invalidate(&binding);
        }
    }

    pub(crate) fn register_renderer(
        &mut self,
        binding: &RendererBinding,
        renderer: sendspin::audio::RendererOwner,
    ) -> Result<(), OutputRouteError> {
        self.validate_binding(binding)?;
        if let Some(record) = self.bindings.get_mut(&binding.lease_id()) {
            record.renderer = Some(renderer);
        }
        Ok(())
    }

    pub(crate) fn observe_actual_output(
        &mut self,
        binding: &RendererBinding,
        observed_version: u64,
        observation: sendspin::audio::OutputRouteObservation,
    ) -> Result<bool, OutputRouteError> {
        self.validate_binding(binding)?;
        if !self.binding_is_active(binding) {
            return Err(OutputRouteError::StaleLease);
        }
        if let sendspin::audio::OutputRouteObservation::Device(id) = observation {
            if let Some(policy) = &self.policy {
                let mut policy = policy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let before = policy.snapshot();
                policy.observe_actual_device(observed_version, &id.to_string());
                if before != policy.snapshot()
                    && let Some((device_id, owner)) = &self.policy_owner
                {
                    let _ = owner.cast(DeviceManagerMessage::OutputRoutePolicyChanged {
                        device_id: device_id.clone(),
                        snapshot: policy.snapshot(),
                    });
                }
            }
        }
        Ok(!self.policy_snapshot().headphones_disconnected)
    }

    pub(crate) fn identity(&self) -> &CanonicalOutputIdentity {
        &self.identity
    }

    pub(crate) fn route_incarnation_id(&self) -> uuid::Uuid {
        self.route_incarnation_id
    }

    pub(crate) fn generation(&self) -> RouteGeneration {
        self.generation
    }

    pub(crate) fn is_available_without_active_binding(&self) -> bool {
        self.phase == RoutePhase::Available && self.bindings.is_empty() && !self.legacy_release_pending_rotation
    }

    pub(crate) fn is_available(&self) -> bool {
        self.phase == RoutePhase::Available && !self.legacy_release_pending_rotation
    }

    pub(crate) fn try_acquire(&mut self, scope: PlayerScope) -> Result<RendererBinding, OutputRouteError> {
        if self.phase != RoutePhase::Available || self.legacy_release_pending_rotation {
            return Err(OutputRouteError::LeaseUnavailable);
        }
        if let Some(existing) = self
            .bindings
            .values()
            .find(|record| record.binding.output_scope().is_none() && record.binding.scope() == scope)
        {
            return match existing.phase {
                BindingPhase::Active => Ok(existing.binding.clone()),
                BindingPhase::Invalidated | BindingPhase::TeardownUnproven | BindingPhase::FinalAcknowledged => {
                    Err(OutputRouteError::LeaseUnavailable)
                }
            };
        }
        if !self.bindings.is_empty() {
            return Err(OutputRouteError::LeaseUnavailable);
        }
        let lease_id = self.next_lease_id()?;
        let (callback_gate_owner, callback_gate) = OutputCallbackGate::new_preparing();
        self.insert_binding(
            RendererBinding::new(
                self.route_incarnation_id,
                scope,
                self.identity.clone(),
                self.generation,
                lease_id,
                callback_gate,
            ),
            callback_gate_owner,
            true,
        )
    }

    #[allow(dead_code)]
    pub(crate) fn try_acquire_scoped(
        &mut self,
        output_scope: RendererOutputScope,
        player_scope: PlayerScope,
    ) -> Result<RendererBinding, OutputRouteError> {
        if self.phase != RoutePhase::Available || self.legacy_release_pending_rotation {
            return Err(OutputRouteError::LeaseUnavailable);
        }
        if let Some(existing) = self
            .bindings
            .values()
            .find(|record| record.binding.output_scope() == Some(&output_scope))
        {
            if existing.binding.scope() != player_scope || existing.phase != BindingPhase::Active {
                return Err(OutputRouteError::LeaseUnavailable);
            }
            return Ok(existing.binding.clone());
        }
        let lease_id = self.next_lease_id()?;
        let (callback_gate_owner, callback_gate) = OutputCallbackGate::new_preparing();
        self.insert_binding(
            RendererBinding::new_scoped(
                self.route_incarnation_id,
                output_scope,
                player_scope,
                self.identity.clone(),
                self.generation,
                lease_id,
                callback_gate,
            ),
            callback_gate_owner,
            false,
        )
    }

    fn next_lease_id(&mut self) -> Result<OutputLeaseId, OutputRouteError> {
        let lease_id = OutputLeaseId::new(self.next_lease_id);
        self.next_lease_id = self
            .next_lease_id
            .checked_add(1)
            .ok_or(OutputRouteError::LeaseIdExhausted)?;
        Ok(lease_id)
    }

    fn insert_binding(
        &mut self,
        binding: RendererBinding,
        callback_gate_owner: OutputCallbackGateOwner,
        requires_legacy_rotation: bool,
    ) -> Result<RendererBinding, OutputRouteError> {
        self.bindings.insert(
            binding.lease_id(),
            BindingRecord {
                renderer: None,
                binding: binding.clone(),
                callback_gate_owner,
                phase: BindingPhase::Active,
                requires_legacy_rotation,
            },
        );
        Ok(binding)
    }

    #[cfg(test)]
    pub(crate) fn publish_callback_current(&mut self, binding: &RendererBinding) -> Result<(), OutputRouteError> {
        self.validate_binding(binding)?;
        let record = self.bindings.get(&binding.lease_id()).expect("validated binding");
        if self.phase != RoutePhase::Available || record.phase != BindingPhase::Active {
            return Err(OutputRouteError::StaleLease);
        }
        if record.binding.callback_is_current() {
            return Ok(());
        }
        record
            .callback_gate_owner
            .publish_current()
            .map_err(|_| OutputRouteError::StaleLease)
    }

    pub(crate) fn validate_binding(&self, binding: &RendererBinding) -> Result<(), OutputRouteError> {
        if binding.route_incarnation_id() != self.route_incarnation_id {
            return Err(OutputRouteError::StaleLease);
        }
        if binding.identity() != &self.identity {
            return Err(OutputRouteError::IdentityMismatch);
        }
        if binding.generation() != self.generation {
            return Err(OutputRouteError::StaleGeneration);
        }
        if self
            .bindings
            .get(&binding.lease_id())
            .is_none_or(|active| &active.binding != binding)
        {
            return Err(OutputRouteError::StaleLease);
        }
        Ok(())
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    pub(crate) fn callback_is_current(&self, binding: &RendererBinding) -> bool {
        self.binding_is_active(binding) && binding.callback_is_current()
    }

    pub(crate) fn binding_is_active(&self, binding: &RendererBinding) -> bool {
        self.phase == RoutePhase::Available
            && self
                .bindings
                .get(&binding.lease_id())
                .is_some_and(|record| record.phase == BindingPhase::Active)
            && self.validate_binding(binding).is_ok()
    }

    pub(crate) fn route_invalidation_is_pending_for(&self, generation: RouteGeneration) -> bool {
        self.generation == generation && matches!(self.phase, RoutePhase::Invalidating | RoutePhase::TeardownUnproven)
    }

    /// Commits a real proof gap to the route owner without inventing a
    /// terminal acknowledgement or changing any binding currentness.
    pub(crate) fn mark_route_teardown_unproven(&mut self, generation: RouteGeneration) -> Result<(), OutputRouteError> {
        if self.generation != generation {
            return Err(OutputRouteError::StaleGeneration);
        }
        match self.phase {
            RoutePhase::Invalidating => {
                self.phase = RoutePhase::TeardownUnproven;
                Ok(())
            }
            RoutePhase::TeardownUnproven => Ok(()),
            RoutePhase::Available => Err(OutputRouteError::NotInvalidated),
        }
    }

    /// Quarantines one exact binding whose terminal teardown is not yet proven.
    ///
    /// This transition never creates a route-wide invalidation. Other bindings
    /// and unrelated new scopes remain current on the same route generation.
    /// If a real route invalidation is already in progress, the existing frozen
    /// generation barrier remains authoritative instead.
    pub(crate) fn commit_binding_teardown_unproven(
        &mut self,
        binding: &RendererBinding,
    ) -> Result<(), OutputRouteError> {
        self.validate_binding(binding)?;

        match self.phase {
            RoutePhase::Available => {
                let record = self.bindings.get_mut(&binding.lease_id()).expect("validated binding");
                match record.phase {
                    BindingPhase::Invalidated | BindingPhase::TeardownUnproven => {
                        record.phase = BindingPhase::TeardownUnproven;
                    }
                    BindingPhase::Active | BindingPhase::FinalAcknowledged => {
                        return Err(OutputRouteError::NotInvalidated);
                    }
                }
                if let Some(output_scope) = binding
                    .output_scope()
                    .filter(|scope| matches!(scope.source, RendererOutputSource::Local))
                {
                    self.binding_failure_snapshot.insert(
                        binding.lease_id(),
                        OutputRouteFailureNotification {
                            output_scope: output_scope.clone(),
                            route_generation: self.generation.get(),
                            lease_id: binding.lease_id().get(),
                            reason: OutputRouteFailureReason::TeardownUnproven,
                        },
                    );
                }
                Ok(())
            }
            RoutePhase::Invalidating | RoutePhase::TeardownUnproven
                if binding.generation() == self.generation && self.frozen_binding_ids.contains(&binding.lease_id()) =>
            {
                self.phase = RoutePhase::TeardownUnproven;
                Ok(())
            }
            _ => Err(OutputRouteError::LeaseUnavailable),
        }
    }

    /// Immutable exact facts for committed local binding quarantines and the
    /// current fatal route generation. DeviceManager copies these into its
    /// delivery-only outbox. Receiver-only synthetic remote scopes are observed
    /// through their authenticated session control path and never enter the
    /// receiver's local Zone delivery outbox.
    pub(crate) fn teardown_unproven_notifications(&self) -> Vec<OutputRouteFailureNotification> {
        let mut notifications = self.binding_failure_snapshot.values().cloned().collect::<Vec<_>>();
        if self.phase == RoutePhase::TeardownUnproven {
            notifications.extend(self.route_failure_snapshot.iter().cloned());
        }
        notifications.sort_by_key(|notification| notification.lease_id);
        notifications.dedup();
        notifications
    }

    pub(crate) fn references_zone_lifetime(
        &self,
        zone_lifetime_id: crate::music_player::types::ZoneLifetimeId,
    ) -> bool {
        self.bindings.values().any(|record| {
            record
                .binding
                .output_scope()
                .is_some_and(|scope| scope.zone_lifetime_id == zone_lifetime_id)
        }) || self
            .binding_failure_snapshot
            .values()
            .any(|failure| failure.output_scope.zone_lifetime_id == zone_lifetime_id)
            || self
                .route_failure_snapshot
                .iter()
                .any(|failure| failure.output_scope.zone_lifetime_id == zone_lifetime_id)
    }

    pub(crate) fn open_slot(&self, binding: &RendererBinding) -> Result<OutputSlot, OutputRouteError> {
        self.validate_binding(binding)?;
        if !self.binding_is_active(binding) {
            return Err(OutputRouteError::StaleLease);
        }
        Ok(OutputSlot {
            binding: binding.clone(),
        })
    }

    pub(crate) fn invalidate(&mut self, binding: &RendererBinding) -> Result<(), OutputRouteError> {
        self.validate_binding(binding)?;
        let record = self.bindings.get_mut(&binding.lease_id()).expect("validated binding");
        if record.phase != BindingPhase::Active {
            if record.phase == BindingPhase::Invalidated && self.phase == RoutePhase::Available {
                // The exact lifecycle owner may have terminal-closed the gate
                // before the stream owner begins renderer finalization. Repeating
                // the same exact invalidation is a no-op, never a reopen.
                return Ok(());
            }
            if record.phase == BindingPhase::Invalidated
                && matches!(self.phase, RoutePhase::Invalidating | RoutePhase::TeardownUnproven)
                && self.frozen_binding_ids.contains(&binding.lease_id())
            {
                // A route-wide invalidation fences every callback before the
                // owning pipeline is asked to teardown. The pipeline's exact
                // teardown path repeats this transition before recording its
                // real terminal acknowledgement; that repeat is idempotent
                // only while the binding remains in the frozen generation.
                return Ok(());
            }
            return Err(OutputRouteError::NotInvalidated);
        }
        record.callback_gate_owner.close_terminal();
        record.phase = BindingPhase::Invalidated;
        Ok(())
    }

    pub(crate) fn invalidate_for_teardown(
        &mut self,
        binding: &RendererBinding,
    ) -> Result<OutputInvalidationOwner, OutputRouteError> {
        let route_barrier_owns_generation =
            matches!(self.phase, RoutePhase::Invalidating | RoutePhase::TeardownUnproven)
                && self.frozen_binding_ids.contains(&binding.lease_id());
        self.invalidate(binding)?;
        Ok(if route_barrier_owns_generation {
            OutputInvalidationOwner::RouteBarrier
        } else {
            OutputInvalidationOwner::Binding
        })
    }

    pub(crate) fn record_final_ack(
        &mut self,
        binding: &RendererBinding,
        ack: TerminalAck,
    ) -> Result<(), OutputRouteError> {
        self.record_final_ack_state(binding, ack.stream_released(), ack.callback_stopped())
    }

    fn record_final_ack_state(
        &mut self,
        binding: &RendererBinding,
        stream_released: bool,
        callback_stopped: bool,
    ) -> Result<(), OutputRouteError> {
        self.validate_binding(binding)?;
        let record = self.bindings.get_mut(&binding.lease_id()).expect("validated binding");
        if !matches!(record.phase, BindingPhase::Invalidated | BindingPhase::TeardownUnproven) {
            return Err(OutputRouteError::NotInvalidated);
        }
        if !stream_released || !callback_stopped {
            return Err(OutputRouteError::TerminalNotAcknowledged);
        }
        record.phase = BindingPhase::FinalAcknowledged;
        Ok(())
    }

    #[cfg(test)]
    /// Advances only the hermetic route-owner state. This is not evidence that
    /// a CPAL callback stopped or that Sendspin emitted a real TerminalAck;
    /// those boundaries remain Task C T3 coverage.
    pub(crate) fn record_final_ack_state_for_test(
        &mut self,
        binding: &RendererBinding,
    ) -> Result<(), OutputRouteError> {
        self.record_final_ack_state(binding, true, true)
    }

    pub(crate) fn release(&mut self, binding: &RendererBinding) -> Result<OutputReleaseDisposition, OutputRouteError> {
        self.validate_binding(binding)?;
        if self
            .bindings
            .get(&binding.lease_id())
            .is_none_or(|record| record.phase != BindingPhase::FinalAcknowledged)
        {
            return Err(OutputRouteError::ReleaseBeforeFinalAck);
        }
        let requires_legacy_rotation = self
            .bindings
            .remove(&binding.lease_id())
            .expect("validated binding")
            .requires_legacy_rotation;
        self.binding_failure_snapshot.remove(&binding.lease_id());
        self.frozen_binding_ids.remove(&binding.lease_id());
        if requires_legacy_rotation && self.bindings.is_empty() && self.phase == RoutePhase::Available {
            self.legacy_release_pending_rotation = true;
            return Ok(OutputReleaseDisposition::RotationRequired);
        }
        Ok(OutputReleaseDisposition::NoRotation)
    }

    pub(crate) fn cancel_unopened(
        &mut self,
        binding: &RendererBinding,
        ack: TerminalAck,
    ) -> Result<(), OutputRouteError> {
        self.validate_binding(binding)?;
        if self
            .bindings
            .get(&binding.lease_id())
            .is_none_or(|record| record.phase != BindingPhase::Active)
        {
            return Err(OutputRouteError::StaleLease);
        }
        if ack.stream_released() || ack.callback_stopped() {
            return Err(OutputRouteError::InvalidUnopenedAck);
        }
        self.bindings
            .get(&binding.lease_id())
            .expect("validated binding")
            .callback_gate_owner
            .close_terminal();
        let requires_legacy_rotation = self
            .bindings
            .remove(&binding.lease_id())
            .expect("validated binding")
            .requires_legacy_rotation;
        if requires_legacy_rotation && self.bindings.is_empty() && self.phase == RoutePhase::Available {
            self.legacy_release_pending_rotation = true;
        }
        Ok(())
    }

    /// Releases only facts covered by trusted LocalDevice stop/join/output
    /// finalization evidence for this exact route generation.
    ///
    /// In an available route, unrelated active bindings are deliberately left
    /// intact and only scope-local quarantines are released. During an explicit
    /// route invalidation, the stopped LocalDevice owned every frozen callback
    /// and stream, so the exact frozen generation can complete its barrier.
    pub(crate) fn finalize_after_runtime_stop(
        &mut self,
        generation: RouteGeneration,
    ) -> Result<usize, OutputRouteError> {
        if generation != self.generation {
            return Err(OutputRouteError::StaleGeneration);
        }
        let released_ids = match self.phase {
            RoutePhase::Available => self
                .bindings
                .iter()
                .filter_map(|(lease_id, record)| (record.phase == BindingPhase::TeardownUnproven).then_some(*lease_id))
                .collect::<Vec<_>>(),
            RoutePhase::Invalidating | RoutePhase::TeardownUnproven => {
                self.frozen_binding_ids.iter().copied().collect::<Vec<_>>()
            }
        };
        for lease_id in &released_ids {
            if let Some(record) = self.bindings.get(lease_id) {
                record.callback_gate_owner.close_terminal();
            }
            self.bindings.remove(lease_id);
            self.frozen_binding_ids.remove(lease_id);
            self.binding_failure_snapshot.remove(lease_id);
        }
        if matches!(self.phase, RoutePhase::Invalidating | RoutePhase::TeardownUnproven)
            && self.frozen_binding_ids.is_empty()
        {
            self.route_failure_snapshot.clear();
        }
        Ok(released_ids.len())
    }

    pub(crate) fn cancel_unopened_and_rotate(
        &mut self,
        binding: &RendererBinding,
        ack: TerminalAck,
    ) -> Result<RouteGeneration, OutputRouteError> {
        self.validate_binding(binding)?;
        if !self.binding_requires_legacy_rotation(binding) {
            return Err(OutputRouteError::ScopedBindingRequiresExactRelease);
        }
        if self
            .bindings
            .get(&binding.lease_id())
            .is_none_or(|record| record.phase != BindingPhase::Active)
        {
            return Err(OutputRouteError::StaleLease);
        }
        if ack.stream_released() || ack.callback_stopped() {
            return Err(OutputRouteError::InvalidUnopenedAck);
        }
        let next_generation = self
            .generation
            .checked_next()
            .ok_or(OutputRouteError::GenerationExhausted)?;
        if self.bindings.len() != 1 {
            return Err(OutputRouteError::RotateBeforeRelease);
        }
        self.bindings
            .get(&binding.lease_id())
            .expect("validated binding")
            .callback_gate_owner
            .close_terminal();
        self.bindings.remove(&binding.lease_id());
        self.generation = next_generation;
        self.legacy_release_pending_rotation = false;
        Ok(self.generation)
    }

    pub(crate) fn complete_terminal_and_rotate(
        &mut self,
        binding: &RendererBinding,
        ack: TerminalAck,
    ) -> Result<RouteGeneration, OutputRouteError> {
        self.complete_terminal_state_and_rotate(binding, ack.stream_released(), ack.callback_stopped())
    }

    fn complete_terminal_state_and_rotate(
        &mut self,
        binding: &RendererBinding,
        stream_released: bool,
        callback_stopped: bool,
    ) -> Result<RouteGeneration, OutputRouteError> {
        self.validate_binding(binding)?;
        if !self.binding_requires_legacy_rotation(binding) {
            return Err(OutputRouteError::ScopedBindingRequiresExactRelease);
        }
        if self
            .bindings
            .get(&binding.lease_id())
            .is_none_or(|record| record.phase != BindingPhase::Invalidated)
        {
            return Err(OutputRouteError::NotInvalidated);
        }
        if !stream_released || !callback_stopped {
            return Err(OutputRouteError::TerminalNotAcknowledged);
        }
        let next_generation = self
            .generation
            .checked_next()
            .ok_or(OutputRouteError::GenerationExhausted)?;
        if self.bindings.len() != 1 {
            return Err(OutputRouteError::RotateBeforeRelease);
        }
        self.bindings.remove(&binding.lease_id());
        self.frozen_binding_ids.remove(&binding.lease_id());
        self.generation = next_generation;
        self.legacy_release_pending_rotation = false;
        Ok(self.generation)
    }

    fn binding_requires_legacy_rotation(&self, binding: &RendererBinding) -> bool {
        self.bindings
            .get(&binding.lease_id())
            .is_some_and(|record| record.requires_legacy_rotation)
    }

    pub(crate) fn rotate(&mut self, identity: CanonicalOutputIdentity) -> Result<RouteGeneration, OutputRouteError> {
        if identity == self.identity && self.phase == RoutePhase::Available && !self.legacy_release_pending_rotation {
            return Ok(self.generation);
        }
        if self.phase != RoutePhase::Available || !self.bindings.is_empty() {
            return Err(OutputRouteError::RotateBeforeRelease);
        }
        self.generation = self
            .generation
            .checked_next()
            .ok_or(OutputRouteError::GenerationExhausted)?;
        self.identity = identity;
        self.legacy_release_pending_rotation = false;
        Ok(self.generation)
    }

    pub(crate) fn advance_available_generation(
        &mut self,
        identity: CanonicalOutputIdentity,
    ) -> Result<RouteGeneration, OutputRouteError> {
        if self.phase != RoutePhase::Available || !self.bindings.is_empty() || self.legacy_release_pending_rotation {
            return Err(OutputRouteError::RotateBeforeRelease);
        }
        self.generation = self
            .generation
            .checked_next()
            .ok_or(OutputRouteError::GenerationExhausted)?;
        self.identity = identity;
        Ok(self.generation)
    }

    #[allow(dead_code)]
    pub(crate) fn begin_route_invalidation(&mut self) -> Result<Vec<RendererBinding>, OutputRouteError> {
        if self.phase != RoutePhase::Available || self.legacy_release_pending_rotation {
            return Err(OutputRouteError::RotateBeforeRelease);
        }
        self.phase = RoutePhase::Invalidating;
        self.frozen_binding_ids = self.bindings.keys().copied().collect();
        self.binding_failure_snapshot.clear();
        for lease_id in &self.frozen_binding_ids {
            self.bindings
                .get(lease_id)
                .expect("frozen binding must remain registered")
                .callback_gate_owner
                .close_terminal();
        }
        let mut frozen = Vec::with_capacity(self.bindings.len());
        for record in self.bindings.values_mut() {
            if matches!(record.phase, BindingPhase::Active | BindingPhase::TeardownUnproven) {
                record.phase = BindingPhase::Invalidated;
            }
            frozen.push(record.binding.clone());
        }
        frozen.sort_by_key(|binding| binding.lease_id().get());
        self.route_failure_snapshot = frozen
            .iter()
            .filter_map(|binding| {
                let output_scope = binding.output_scope()?;
                if !matches!(output_scope.source, RendererOutputSource::Local) {
                    return None;
                }
                Some(OutputRouteFailureNotification {
                    output_scope: output_scope.clone(),
                    route_generation: self.generation.get(),
                    lease_id: binding.lease_id().get(),
                    reason: OutputRouteFailureReason::TeardownUnproven,
                })
            })
            .collect();
        Ok(frozen)
    }

    #[allow(dead_code)]
    pub(crate) fn record_route_terminal(
        &mut self,
        binding: &RendererBinding,
        ack: TerminalAck,
    ) -> Result<(), OutputRouteError> {
        self.record_route_terminal_state(binding, ack.stream_released(), ack.callback_stopped())
    }

    fn record_route_terminal_state(
        &mut self,
        binding: &RendererBinding,
        stream_released: bool,
        callback_stopped: bool,
    ) -> Result<(), OutputRouteError> {
        self.validate_binding(binding)?;
        if !matches!(self.phase, RoutePhase::Invalidating | RoutePhase::TeardownUnproven)
            || !self.frozen_binding_ids.contains(&binding.lease_id())
        {
            return Err(OutputRouteError::NotInvalidated);
        }
        match self.record_final_ack_state(binding, stream_released, callback_stopped) {
            Ok(()) => Ok(()),
            Err(OutputRouteError::TerminalNotAcknowledged) => {
                self.phase = RoutePhase::TeardownUnproven;
                Err(OutputRouteError::TerminalNotAcknowledged)
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(test)]
    pub(crate) fn record_route_terminal_state_for_test(
        &mut self,
        binding: &RendererBinding,
        stream_released: bool,
        callback_stopped: bool,
    ) -> Result<(), OutputRouteError> {
        self.record_route_terminal_state(binding, stream_released, callback_stopped)
    }

    #[allow(dead_code)]
    pub(crate) fn finish_route_invalidation(
        &mut self,
        identity: CanonicalOutputIdentity,
    ) -> Result<RouteGeneration, OutputRouteError> {
        if !matches!(self.phase, RoutePhase::Invalidating | RoutePhase::TeardownUnproven)
            || !self.bindings.is_empty()
            || !self.frozen_binding_ids.is_empty()
        {
            return Err(OutputRouteError::TerminalNotAcknowledged);
        }
        self.generation = self
            .generation
            .checked_next()
            .ok_or(OutputRouteError::GenerationExhausted)?;
        self.identity = identity;
        self.phase = RoutePhase::Available;
        self.route_failure_snapshot.clear();
        self.legacy_release_pending_rotation = false;
        Ok(self.generation)
    }
}

#[cfg(test)]
mod tests {
    // New feature-gated generation cases use the registered
    // `t2_heavy_sync_gate0_route_contract_` entry via `sync-gate0-probe`.
    use sendspin::audio::{RendererOwner, RendererQueueLimits, TerminalOutcome};

    use super::*;

    fn identity(device_id: &str) -> CanonicalOutputIdentity {
        CanonicalOutputIdentity::from_authoritative_ids("WASAPI", device_id)
    }

    fn scope_and_ack() -> (PlayerScope, TerminalAck) {
        let owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let scope = owner.mint_scope().unwrap();
        let outcome = owner.teardown(scope);
        let finalization = match outcome {
            TerminalOutcome::Won(finalization)
            | TerminalOutcome::Lost(finalization)
            | TerminalOutcome::AlreadyFinalized(finalization) => finalization,
            TerminalOutcome::StaleScope => panic!("expected immediate finalization"),
        };
        (scope, finalization.ack)
    }

    fn two_scopes() -> (PlayerScope, PlayerScope) {
        let owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let first = owner.mint_scope().unwrap();
        let _ = owner.teardown(first);
        let second = owner.mint_scope().unwrap();
        assert_ne!(first, second);
        (first, second)
    }

    fn output_scope(seed: u128) -> RendererOutputScope {
        RendererOutputScope::local_precise(
            format!("zone-{seed}"),
            crate::music_player::types::ZoneLifetimeId::new(),
            "participant-a".into(),
            "output-a".into(),
            crate::music_player::types::StreamExecutionTuple::new(uuid::Uuid::from_u128(seed), 1, 1),
        )
    }
    fn two_execution_scopes() -> ((RendererOutputScope, PlayerScope), (RendererOutputScope, PlayerScope)) {
        let first_owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let second_owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let first_player_scope = first_owner.mint_scope().unwrap();
        let second_player_scope = second_owner.mint_scope().unwrap();
        assert_eq!(first_player_scope, second_player_scope);
        (
            (output_scope(1), first_player_scope),
            (output_scope(2), second_player_scope),
        )
    }

    fn two_precise_execution_scopes() -> ((RendererOutputScope, PlayerScope), (RendererOutputScope, PlayerScope)) {
        let first_owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let second_owner = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let first_player_scope = first_owner.mint_scope().unwrap();
        let second_player_scope = second_owner.mint_scope().unwrap();
        let first_execution = crate::music_player::types::StreamExecutionTuple::new(uuid::Uuid::from_u128(101), 1, 1);
        let second_execution = crate::music_player::types::StreamExecutionTuple::new(uuid::Uuid::from_u128(102), 1, 1);
        (
            (
                RendererOutputScope::precise_for_test("zone-precise-a", "output-a", first_execution),
                first_player_scope,
            ),
            (
                RendererOutputScope::precise_for_test("zone-precise-b", "output-a", second_execution),
                second_player_scope,
            ),
        )
    }

    #[test]
    fn precise_same_route_two_scopes_acquire_independent_bindings() {
        let ((first_scope, first_player), (second_scope, second_player)) = two_precise_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));

        let first = route.try_acquire_scoped(first_scope, first_player).unwrap();
        let second = route.try_acquire_scoped(second_scope, second_player).unwrap();

        assert_eq!(first.generation(), second.generation());
        assert_ne!(first.lease_id(), second.lease_id());
        assert_eq!(route.validate_binding(&first), Ok(()));
        assert_eq!(route.validate_binding(&second), Ok(()));
    }

    #[test]
    fn precise_stopping_one_scope_preserves_peer_renderer() {
        let ((first_scope, first_player), (second_scope, second_player)) = two_precise_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route.try_acquire_scoped(first_scope, first_player).unwrap();
        let second = route.try_acquire_scoped(second_scope, second_player).unwrap();

        route.publish_callback_current(&first).unwrap();
        route.publish_callback_current(&second).unwrap();
        assert!(route.callback_is_current(&first));
        assert!(route.callback_is_current(&second));

        route.invalidate(&first).unwrap();
        assert!(!route.callback_is_current(&first));
        assert!(route.callback_is_current(&second));
        route.record_final_ack_state_for_test(&first).unwrap();
        route.release(&first).unwrap();

        assert_eq!(route.validate_binding(&first), Err(OutputRouteError::StaleLease));
        assert_eq!(route.validate_binding(&second), Ok(()));
        assert!(route.callback_is_current(&second));
        assert_eq!(route.generation(), RouteGeneration::INITIAL);
    }

    #[test]
    fn precise_late_terminal_cannot_release_replacement_or_peer() {
        let ((first_scope, first_player), (second_scope, second_player)) = two_precise_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route.try_acquire_scoped(first_scope.clone(), first_player).unwrap();
        let peer = route.try_acquire_scoped(second_scope.clone(), second_player).unwrap();
        route.begin_route_invalidation().unwrap();
        for binding in [&first, &peer] {
            route.record_route_terminal_state_for_test(binding, true, true).unwrap();
            route.release(binding).unwrap();
        }
        route.finish_route_invalidation(identity("device-a")).unwrap();

        let replacement = route.try_acquire_scoped(first_scope, first_player).unwrap();
        let current_peer = route.try_acquire_scoped(second_scope, second_player).unwrap();

        assert_eq!(
            route.record_route_terminal_state_for_test(&first, true, true),
            Err(OutputRouteError::StaleGeneration)
        );
        assert_eq!(route.release(&first), Err(OutputRouteError::StaleGeneration));
        assert_eq!(route.validate_binding(&replacement), Ok(()));
        assert_eq!(route.validate_binding(&current_peer), Ok(()));
    }

    #[test]
    fn route_generation_and_lease_enforce_drop_before_open_order() {
        let (scope, ack) = scope_and_ack();
        let (_, distinct_scope) = two_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route.try_acquire(scope).unwrap();
        assert_eq!(route.try_acquire(scope), Ok(first.clone()));
        assert_eq!(
            route.try_acquire(distinct_scope),
            Err(OutputRouteError::LeaseUnavailable)
        );
        assert_eq!(route.release(&first), Err(OutputRouteError::ReleaseBeforeFinalAck));
        assert_eq!(
            route.rotate(identity("device-b")),
            Err(OutputRouteError::RotateBeforeRelease)
        );

        route.invalidate(&first).unwrap();
        assert_eq!(route.release(&first), Err(OutputRouteError::ReleaseBeforeFinalAck));
        assert_eq!(
            route.record_final_ack(&first, ack),
            Err(OutputRouteError::TerminalNotAcknowledged)
        );
        route.record_final_ack_state(&first, true, true).unwrap();
        route.release(&first).unwrap();
        assert_eq!(route.rotate(identity("device-b")).unwrap().get(), 2);

        let second = route.try_acquire(scope).unwrap();
        assert_eq!(second.identity().device_id(), "device-b");
        assert_eq!(second.generation().get(), 2);
        assert_eq!(route.invalidate(&first), Err(OutputRouteError::IdentityMismatch));
    }

    #[test]
    fn same_name_is_not_identity_and_stale_generation_is_fenced() {
        let (scope, ack) = scope_and_ack();
        let mut route = OutputRouteOwner::new(CanonicalOutputIdentity::from_authoritative_ids("WASAPI", "stable-a"));
        let first = route.try_acquire(scope).unwrap();
        route.invalidate(&first).unwrap();
        assert_eq!(
            route.record_final_ack(&first, ack),
            Err(OutputRouteError::TerminalNotAcknowledged)
        );
        route.record_final_ack_state(&first, true, true).unwrap();
        route.release(&first).unwrap();
        route
            .rotate(CanonicalOutputIdentity::from_authoritative_ids("WASAPI", "stable-b"))
            .unwrap();
        assert_eq!(route.invalidate(&first), Err(OutputRouteError::IdentityMismatch));
        assert_eq!(route.validate_binding(&first), Err(OutputRouteError::IdentityMismatch));
        assert_eq!(
            route.record_final_ack(&first, ack),
            Err(OutputRouteError::IdentityMismatch)
        );
    }

    #[test]
    fn sync_gate0_integration_default_route_duplicate_topology_preserves_generation_and_lease() {
        let (scope, _) = scope_and_ack();
        let current = identity("device-a");
        let mut route = OutputRouteOwner::new(current.clone());
        let binding = route.try_acquire(scope).unwrap();

        let mut distinct_incarnation = OutputRouteOwner::new(current.clone());
        let same_identity_binding = distinct_incarnation.try_acquire(scope).unwrap();
        assert_eq!(binding, same_identity_binding);
        assert!(!format!("{binding:?}").contains("route_incarnation_id"));
        assert_eq!(
            route.validate_binding(&same_identity_binding),
            Err(OutputRouteError::StaleLease)
        );

        assert_eq!(route.rotate(current).unwrap(), RouteGeneration::INITIAL);
        assert_eq!(route.generation(), RouteGeneration::INITIAL);
        assert_eq!(route.validate_binding(&binding), Ok(()));
    }

    #[test]
    fn t2_heavy_sync_gate0_route_contract_available_generation_advances_for_same_logical_identity() {
        let current = identity("aaudio:-1");
        let mut route = OutputRouteOwner::new(current.clone());

        assert_eq!(route.advance_available_generation(current).unwrap().get(), 2);
        assert_eq!(route.generation().get(), 2);
    }

    #[test]
    fn t2_heavy_sync_gate0_route_contract_available_generation_rejects_active_or_released_route() {
        let (scope, _) = scope_and_ack();
        let current = identity("aaudio:-1");
        let mut active = OutputRouteOwner::new(current.clone());
        let binding = active.try_acquire(scope).unwrap();
        assert_eq!(
            active.advance_available_generation(current.clone()),
            Err(OutputRouteError::RotateBeforeRelease)
        );
        assert_eq!(active.generation(), RouteGeneration::INITIAL);

        active.invalidate(&binding).unwrap();
        active.record_final_ack_state_for_test(&binding).unwrap();
        active.release(&binding).unwrap();
        assert_eq!(
            active.advance_available_generation(current),
            Err(OutputRouteError::RotateBeforeRelease)
        );
        assert_eq!(active.generation(), RouteGeneration::INITIAL);
    }

    #[test]
    fn sync_gate0_integration_default_route_finalization_failure_does_not_partially_release() {
        let (scope, _) = scope_and_ack();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let binding = route.try_acquire(scope).unwrap();
        route.invalidate(&binding).unwrap();

        assert_eq!(
            route.complete_terminal_state_and_rotate(&binding, true, false),
            Err(OutputRouteError::TerminalNotAcknowledged)
        );
        assert_eq!(route.validate_binding(&binding), Ok(()));
        assert_eq!(
            route
                .complete_terminal_state_and_rotate(&binding, true, true)
                .unwrap()
                .get(),
            2
        );
        assert!(route.try_acquire(scope).is_ok());
    }

    #[test]
    fn sync_gate0_integration_default_route_terminal_barrier_allows_reopen() {
        let (scope, _) = scope_and_ack();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let binding = route.try_acquire(scope).unwrap();

        route.invalidate(&binding).unwrap();
        assert_eq!(
            route
                .complete_terminal_state_and_rotate(&binding, true, true)
                .unwrap()
                .get(),
            2
        );
        assert!(route.try_acquire(scope).is_ok());
    }

    #[test]
    fn output_route_owner_allows_multiple_bindings_in_one_generation() {
        let ((first_output_scope, first_player_scope), (second_output_scope, second_player_scope)) =
            two_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));

        let first = route
            .try_acquire_scoped(first_output_scope.clone(), first_player_scope)
            .unwrap();
        let first_retry = route
            .try_acquire_scoped(first_output_scope.clone(), first_player_scope)
            .unwrap();
        let second = route
            .try_acquire_scoped(second_output_scope.clone(), second_player_scope)
            .unwrap();

        assert_eq!(first_retry, first);
        assert_eq!(first.scope(), second.scope());
        assert_eq!(first.output_scope(), Some(&first_output_scope));
        assert_eq!(second.output_scope(), Some(&second_output_scope));
        assert_ne!(first.lease_id(), second.lease_id());
        assert_eq!(first.generation(), RouteGeneration::INITIAL);
        assert_eq!(second.generation(), RouteGeneration::INITIAL);
        assert_eq!(route.validate_binding(&first), Ok(()));
        assert_eq!(route.validate_binding(&second), Ok(()));
    }

    #[test]
    fn output_route_owner_preparing_binding_is_active_before_callback_publication() {
        let (scope, _) = scope_and_ack();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let binding = route.try_acquire(scope).unwrap();

        assert!(route.binding_is_active(&binding));
        assert!(!route.callback_is_current(&binding));

        route.invalidate(&binding).unwrap();
        assert!(!route.binding_is_active(&binding));
    }

    #[test]
    fn output_route_owner_release_is_scope_local() {
        let ((first_output_scope, first_player_scope), (second_output_scope, second_player_scope)) =
            two_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route
            .try_acquire_scoped(first_output_scope.clone(), first_player_scope)
            .unwrap();
        let second = route
            .try_acquire_scoped(second_output_scope, second_player_scope)
            .unwrap();

        route.invalidate(&first).unwrap();
        assert_eq!(
            route.try_acquire_scoped(first_output_scope.clone(), first_player_scope),
            Err(OutputRouteError::LeaseUnavailable)
        );
        assert_eq!(
            route.complete_terminal_state_and_rotate(&first, true, true),
            Err(OutputRouteError::ScopedBindingRequiresExactRelease)
        );
        route.record_final_ack_state_for_test(&first).unwrap();
        route.release(&first).unwrap();

        assert_eq!(route.generation(), RouteGeneration::INITIAL);
        assert_eq!(route.validate_binding(&first), Err(OutputRouteError::StaleLease));
        assert_eq!(route.validate_binding(&second), Ok(()));
        assert!(route.binding_is_active(&second));
        assert!(!route.callback_is_current(&second));

        route.invalidate(&second).unwrap();
        route.record_final_ack_state_for_test(&second).unwrap();
        route.release(&second).unwrap();
        assert_eq!(route.generation(), RouteGeneration::INITIAL);
        assert!(route.try_acquire_scoped(first_output_scope, first_player_scope).is_ok());
    }

    #[test]
    fn output_route_owner_late_terminal_cannot_release_current_or_peer_binding() {
        let ((first_output_scope, first_player_scope), (second_output_scope, second_player_scope)) =
            two_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route
            .try_acquire_scoped(first_output_scope.clone(), first_player_scope)
            .unwrap();
        let second = route
            .try_acquire_scoped(second_output_scope.clone(), second_player_scope)
            .unwrap();
        route.begin_route_invalidation().unwrap();
        for binding in [&first, &second] {
            route.record_route_terminal_state_for_test(binding, true, true).unwrap();
            route.release(binding).unwrap();
        }
        assert_eq!(route.finish_route_invalidation(identity("device-a")).unwrap().get(), 2);

        let current = route
            .try_acquire_scoped(first_output_scope, first_player_scope)
            .unwrap();
        let peer = route
            .try_acquire_scoped(second_output_scope, second_player_scope)
            .unwrap();
        assert_eq!(
            route.record_route_terminal_state_for_test(&first, true, true),
            Err(OutputRouteError::StaleGeneration)
        );
        assert_eq!(route.release(&first), Err(OutputRouteError::StaleGeneration));
        assert_eq!(route.validate_binding(&current), Ok(()));
        assert_eq!(route.validate_binding(&peer), Ok(()));
    }

    #[test]
    fn output_route_owner_invalidation_waits_for_all_binding_terminal_proofs() {
        let ((first_output_scope, first_player_scope), (second_output_scope, second_player_scope)) =
            two_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route
            .try_acquire_scoped(first_output_scope, first_player_scope)
            .unwrap();
        let second = route
            .try_acquire_scoped(second_output_scope, second_player_scope)
            .unwrap();
        let frozen = route.begin_route_invalidation().unwrap();
        assert_eq!(frozen, vec![first.clone(), second.clone()]);

        route.record_route_terminal_state_for_test(&first, true, true).unwrap();
        route.release(&first).unwrap();
        assert_eq!(
            route.finish_route_invalidation(identity("device-a")),
            Err(OutputRouteError::TerminalNotAcknowledged)
        );
        assert_eq!(route.generation(), RouteGeneration::INITIAL);

        route.record_route_terminal_state_for_test(&second, true, true).unwrap();
        route.release(&second).unwrap();
        assert_eq!(route.finish_route_invalidation(identity("device-a")).unwrap().get(), 2);
    }

    #[test]
    fn output_route_owner_unproven_terminal_keeps_generation_frozen() {
        let ((first_output_scope, first_player_scope), (second_output_scope, second_player_scope)) =
            two_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route
            .try_acquire_scoped(first_output_scope.clone(), first_player_scope)
            .unwrap();
        let second = route
            .try_acquire_scoped(second_output_scope, second_player_scope)
            .unwrap();
        route.begin_route_invalidation().unwrap();

        assert_eq!(
            route.record_route_terminal_state_for_test(&first, true, false),
            Err(OutputRouteError::TerminalNotAcknowledged)
        );
        assert_eq!(
            route.try_acquire_scoped(first_output_scope, first_player_scope),
            Err(OutputRouteError::LeaseUnavailable)
        );
        assert_eq!(
            route.finish_route_invalidation(identity("device-a")),
            Err(OutputRouteError::TerminalNotAcknowledged)
        );
        assert_eq!(route.generation(), RouteGeneration::INITIAL);
        assert_eq!(route.validate_binding(&second), Ok(()));
    }

    #[test]
    fn output_route_owner_commits_fatal_snapshot_only_for_current_invalidating_generation() {
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let ((first_output_scope, first_scope), (second_output_scope, second_scope)) = two_execution_scopes();
        let first = route
            .try_acquire_scoped(first_output_scope.clone(), first_scope)
            .expect("first scoped binding");
        let second = route
            .try_acquire_scoped(second_output_scope.clone(), second_scope)
            .expect("second scoped binding");
        let generation = route.generation();

        route.begin_route_invalidation().expect("begin invalidation");
        assert!(route.teardown_unproven_notifications().is_empty());
        route
            .record_route_terminal_state_for_test(&first, true, true)
            .expect("first binding terminal proof");
        route.release(&first).expect("first binding release");
        assert_eq!(
            route.mark_route_teardown_unproven(generation.checked_next().unwrap()),
            Err(OutputRouteError::StaleGeneration)
        );
        route
            .mark_route_teardown_unproven(generation)
            .expect("commit proof gap");
        route
            .mark_route_teardown_unproven(generation)
            .expect("repeat is idempotent");

        assert_eq!(
            route.teardown_unproven_notifications(),
            vec![
                OutputRouteFailureNotification {
                    output_scope: first_output_scope,
                    route_generation: generation.get(),
                    lease_id: first.lease_id().get(),
                    reason: OutputRouteFailureReason::TeardownUnproven,
                },
                OutputRouteFailureNotification {
                    output_scope: second_output_scope,
                    route_generation: generation.get(),
                    lease_id: second.lease_id().get(),
                    reason: OutputRouteFailureReason::TeardownUnproven,
                }
            ]
        );
    }

    #[test]
    fn binding_teardown_closes_only_exact_callback_gate() {
        let ((first_output_scope, first_scope), (second_output_scope, second_scope)) = two_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route.try_acquire_scoped(first_output_scope, first_scope).unwrap();
        let second = route.try_acquire_scoped(second_output_scope, second_scope).unwrap();
        route.publish_callback_current(&first).unwrap();
        route.publish_callback_current(&second).unwrap();

        route.invalidate(&first).unwrap();

        assert!(!first.callback_gate().is_current());
        assert!(second.callback_gate().is_current());
        assert_eq!(route.generation(), RouteGeneration::INITIAL);
    }

    #[test]
    fn route_invalidation_closes_all_frozen_callback_gates_before_proof() {
        let ((first_output_scope, first_scope), (second_output_scope, second_scope)) = two_execution_scopes();
        let mut route = OutputRouteOwner::new(identity("device-a"));
        let first = route.try_acquire_scoped(first_output_scope, first_scope).unwrap();
        let second = route.try_acquire_scoped(second_output_scope, second_scope).unwrap();
        route.publish_callback_current(&first).unwrap();
        route.publish_callback_current(&second).unwrap();

        let frozen = route.begin_route_invalidation().unwrap();

        assert_eq!(frozen, vec![first.clone(), second.clone()]);
        assert!(frozen.iter().all(|binding| !binding.callback_gate().is_current()));
        assert_eq!(
            route.finish_route_invalidation(identity("device-a")),
            Err(OutputRouteError::TerminalNotAcknowledged)
        );
    }
}
