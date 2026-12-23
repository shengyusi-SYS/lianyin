use cpal::traits::DeviceTrait;
#[cfg(feature = "sync-gate0-probe")]
use parking_lot::Mutex;
#[cfg(feature = "sync-gate0-probe")]
use sendspin::audio::{AudioFormat, Codec, SyncedPlayerConfig};
use sendspin::audio::{DeviceDelayError, DeviceDelayMs, ReanchorRequired};

use super::diagnostics::SyncDiagnosticReporter;
use sendspin::audio::{
    OpenError, OutputBackendError, PlayerScope, RendererOperationOutcome, RendererOwner, RendererQueueLimits,
    SyncedPlayer, TerminalAck, TerminalOutcome,
};
#[cfg(feature = "sync-gate0-probe")]
use sendspin::sync::ClockSync;
use std::sync::Arc;
use std::time::Instant;

use crate::music_player::actors::local_device::output_slot::{
    OutputInvalidationOwner, OutputReleaseDisposition, OutputRouteError, OutputRouteOwner, OutputSlot,
    SharedOutputRoute,
};
use crate::music_player::actors::local_device::renderer_binding::{RendererBinding, RouteGeneration};
use crate::music_player::types::{OutputRouteFailureReason, RendererOutputScope};

mod retirement;
pub(super) use retirement::RetainedLeasedStream;

fn classify_output_route_error(error: &OutputRouteError) -> OutputRouteFailureReason {
    match error {
        OutputRouteError::IdentityMismatch | OutputRouteError::StaleGeneration | OutputRouteError::StaleLease => {
            OutputRouteFailureReason::StaleRouteGeneration
        }
        _ => OutputRouteFailureReason::OutputOpenFailed,
    }
}

pub(crate) fn classify_output_open_error(error: &OpenError) -> OutputRouteFailureReason {
    match error {
        OpenError::IdentityMismatch | OpenError::StaleGeneration => OutputRouteFailureReason::StaleRouteGeneration,
        _ => OutputRouteFailureReason::OutputOpenFailed,
    }
}

pub(crate) fn classify_output_teardown_error(error: &OpenError) -> OutputRouteFailureReason {
    match error {
        OpenError::IdentityMismatch | OpenError::StaleGeneration => OutputRouteFailureReason::StaleRouteGeneration,
        _ => OutputRouteFailureReason::TeardownUnproven,
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum OutputOpenFailure {
    #[error("output open failed: {source}")]
    Open {
        #[source]
        source: OpenError,
    },
    #[error("output open failed: {primary}; cleanup failed: {cleanup}")]
    Cleanup {
        primary: OpenError,
        #[source]
        cleanup: OpenError,
    },
}

impl OutputOpenFailure {
    pub(crate) fn open(source: OpenError) -> Self {
        Self::Open { source }
    }

    pub(crate) fn cleanup(primary: OpenError, cleanup: OpenError) -> Self {
        Self::Cleanup { primary, cleanup }
    }

    pub(crate) fn reason(&self) -> OutputRouteFailureReason {
        match self {
            Self::Open { source } => classify_output_open_error(source),
            Self::Cleanup { cleanup, .. } => classify_output_teardown_error(cleanup),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RendererTerminalObservation {
    pub(crate) boundary_us: Option<i64>,
    pub(crate) fault: Option<sendspin::audio::RendererFault>,
}

pub(crate) struct RendererTerminalWatch {
    handle: tokio::task::JoinHandle<()>,
}

impl RendererTerminalWatch {
    pub(crate) fn spawn(
        renderer: RendererOwner,
        scope: PlayerScope,
        mut diagnostics: Option<SyncDiagnosticReporter>,
        on_terminal: std::sync::Arc<dyn Fn(RendererTerminalObservation) + Send + Sync>,
    ) -> Self {
        let handle = tokio::spawn(async move {
            let mut poll = tokio::time::interval(std::time::Duration::from_millis(10));
            loop {
                poll.tick().await;
                // Routine polling must not acquire the playback owner's mutex.
                // The hint is not proof: terminal delivery still reads exact health.
                if renderer.needs_terminal_check(scope) {
                    match renderer.health(scope) {
                        Ok(health) if health.terminal().is_some() || health.fault().is_some() => {
                            if let Some(reporter) = diagnostics.as_mut() {
                                reporter.report_terminal(health);
                            }
                            on_terminal(RendererTerminalObservation {
                                boundary_us: renderer.media_boundary_us(scope).ok().flatten(),
                                fault: health.fault(),
                            });
                            return;
                        }
                        Err(RendererOperationOutcome::StaleScope) => return,
                        _ => {}
                    }
                }
                if let Some(reporter) = diagnostics.as_mut() {
                    reporter.observe();
                }
            }
        });
        Self { handle }
    }

    pub(crate) fn cancel(&mut self) {
        self.handle.abort();
    }
}

impl Drop for RendererTerminalWatch {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn map_route_error(error: OutputRouteError) -> OpenError {
    match error {
        OutputRouteError::LeaseUnavailable => OpenError::LeaseUnavailable,
        OutputRouteError::IdentityMismatch => OpenError::IdentityMismatch,
        OutputRouteError::StaleGeneration | OutputRouteError::StaleLease => OpenError::StaleGeneration,
        other => OpenError::Backend(OutputBackendError::new(other.to_string())),
    }
}

fn lock_route(route: &SharedOutputRoute) -> Result<std::sync::MutexGuard<'_, OutputRouteOwner>, OpenError> {
    route
        .lock()
        .map_err(|_| OpenError::Backend(OutputBackendError::new("output route authority poisoned")))
}

fn observe_prepared_output_route(
    route: &SharedOutputRoute,
    binding: &RendererBinding,
    renderer: &RendererOwner,
    scope: PlayerScope,
    policy_version: u64,
    #[cfg(test)] hardwareless: bool,
) -> Result<(), OpenError> {
    let observation = renderer.output_route(scope).map_err(OpenError::Backend)?;
    #[cfg(test)]
    let observation = if hardwareless {
        lock_route(route)?.test_opened_observation()
    } else {
        observation
    };
    if lock_route(route)?
        .observe_actual_output(binding, policy_version, observation)
        .map_err(map_route_error)?
    {
        Ok(())
    } else {
        Err(OpenError::Backend(OutputBackendError::new(
            "output is waiting for headphones or explicit Play",
        )))
    }
}

fn identity_matches_device(
    expected: &crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity,
    actual_host: &str,
    actual_device_id: &str,
) -> bool {
    expected.host_backend() == actual_host && expected.device_id() == actual_device_id
}

fn cleanup_error(context: &str, primary: &impl std::fmt::Display, cleanup: OpenError) -> OpenError {
    OpenError::Backend(OutputBackendError::new(format!(
        "{context}: {primary}; output cleanup failed: {cleanup}"
    )))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DeviceDelayApplyError {
    #[error("output route rejected delay update: {0}")]
    Route(#[from] OpenError),
    #[error("invalid device delay: {0}")]
    Delay(#[from] DeviceDelayError),
}

pub(crate) fn apply_device_delay(
    route: &SharedOutputRoute,
    binding: &RendererBinding,
    delay_ms: f64,
    actuator: impl FnOnce(PlayerScope, DeviceDelayMs) -> ReanchorRequired,
) -> Result<ReanchorRequired, DeviceDelayApplyError> {
    let route_owner = lock_route(route)?;
    // Establishment applies delay before runtime publication; a preparing
    // binding is eligible without opening its callback gate.
    if !route_owner.binding_is_active(binding) {
        return Err(DeviceDelayApplyError::Route(OpenError::StaleGeneration));
    }
    let delay = DeviceDelayMs::new(delay_ms)?;
    let outcome = actuator(binding.scope(), delay);
    drop(route_owner);
    Ok(outcome)
}

#[cfg(feature = "sync-gate0-probe")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UnsupportedOutputProbe {
    pub(crate) callback_count_before: u64,
    pub(crate) callback_count_after: u64,
    pub(crate) stream_released: bool,
    pub(crate) callback_stopped: bool,
}

#[cfg(feature = "sync-gate0-probe")]
struct UnsupportedOutputCleanupGuard {
    route: SharedOutputRoute,
    binding: RendererBinding,
    renderer: RendererOwner,
    scope: PlayerScope,
    active: bool,
}

#[cfg(feature = "sync-gate0-probe")]
impl UnsupportedOutputCleanupGuard {
    fn new(prepared: &PreparedOutputLease) -> Self {
        Self {
            route: prepared.route.clone(),
            binding: prepared.slot.binding().clone(),
            renderer: prepared.renderer.clone(),
            scope: prepared.scope,
            active: true,
        }
    }

    fn cleanup_once(&self) -> Result<TerminalAck, OpenError> {
        let ack = self
            .renderer
            .teardown(self.scope)
            .finalization()
            .ok_or(OpenError::StaleGeneration)?
            .ack;
        let mut route = lock_route(&self.route)?;
        if ack.stream_released() || ack.callback_stopped() {
            route.invalidate(&self.binding).map_err(map_route_error)?;
            route
                .complete_terminal_and_rotate(&self.binding, ack)
                .map_err(map_route_error)?;
        } else {
            route
                .cancel_unopened_and_rotate(&self.binding, ack)
                .map_err(map_route_error)?;
        }
        Ok(ack)
    }

    fn finish(mut self) -> Result<TerminalAck, OpenError> {
        let result = self.cleanup_once();
        if result.is_ok() {
            self.active = false;
        }
        result
    }
}

#[cfg(feature = "sync-gate0-probe")]
impl Drop for UnsupportedOutputCleanupGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = self.cleanup_once();
        }
    }
}

#[cfg(feature = "sync-gate0-probe")]
pub(crate) fn probe_unsupported_output_contract(
    route: SharedOutputRoute,
    device: cpal::Device,
    clock_sync: Arc<Mutex<ClockSync>>,
) -> Result<UnsupportedOutputProbe, OpenError> {
    let limits = RendererQueueLimits::new(96_000, 64, 48_000)
        .map_err(|_| OpenError::Backend(OutputBackendError::new("invalid probe renderer limits")))?;
    let prepared = PreparedOutputLease::prepare_inner(route, Some(device.clone()), limits, None, None)?;
    let cleanup = UnsupportedOutputCleanupGuard::new(&prepared);
    let before = prepared
        .renderer
        .health(prepared.scope)
        .map_err(|_| OpenError::StaleGeneration)?;
    let unsupported = AudioFormat {
        codec: Codec::Pcm,
        sample_rate: 48_000,
        channels: 0,
        bit_depth: 32,
        codec_header: None,
    };
    match SyncedPlayer::new_with_renderer(
        unsupported,
        clock_sync,
        SyncedPlayerConfig::new(device),
        prepared.renderer().clone(),
        prepared.scope(),
    ) {
        Err(OpenError::UnsupportedFormat) => {}
        Err(error) => {
            return match cleanup.finish() {
                Ok(_) => Err(error),
                Err(cleanup) => Err(cleanup_error(
                    "unsupported output probe preflight failed",
                    &error,
                    cleanup,
                )),
            };
        }
        Ok(player) => {
            let primary = OpenError::Backend(OutputBackendError::new("unsupported output format unexpectedly opened"));
            let _ = player.teardown();
            return match cleanup.finish() {
                Ok(_) => Err(primary),
                Err(cleanup) => Err(cleanup_error(
                    "unsupported output unexpectedly opened",
                    &primary,
                    cleanup,
                )),
            };
        }
    }
    let after = prepared
        .renderer
        .health(prepared.scope)
        .map_err(|_| OpenError::StaleGeneration)?;
    let ack = cleanup.finish()?;
    Ok(UnsupportedOutputProbe {
        callback_count_before: before.callback_count(),
        callback_count_after: after.callback_count(),
        stream_released: ack.stream_released(),
        callback_stopped: ack.callback_stopped(),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LeasedRoutePhase {
    Active,
    Invalidated,
    FinalAcked,
    LeaseReleased,
    BindingReleased,
    RouteInvalidationReleased,
    GenerationRotated,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ProbeFinalizationError {
    #[error("output finalization operation is illegal in the current phase")]
    WrongPhase,
    #[cfg(any(test, feature = "sync-gate0-probe"))]
    #[error("renderer rejected final provenance read: {0:?}")]
    Renderer(RendererOperationOutcome),
    #[error("output route authority failed: {0}")]
    RouteAuthority(#[from] OpenError),
    #[error("output route finalization rejected the transition: {0}")]
    Route(OutputRouteError),
}

fn probe_finalization_open_error(error: ProbeFinalizationError) -> OpenError {
    match error {
        ProbeFinalizationError::RouteAuthority(error) => error,
        ProbeFinalizationError::Route(error) => map_route_error(error),
        other => OpenError::Backend(OutputBackendError::new(other.to_string())),
    }
}

struct LeasedRouteFinalizer {
    route: SharedOutputRoute,
    binding: RendererBinding,
    phase: LeasedRoutePhase,
    invalidation_owner: Option<OutputInvalidationOwner>,
    #[cfg(test)]
    hardwareless: bool,
}

impl LeasedRouteFinalizer {
    fn new(route: SharedOutputRoute, binding: RendererBinding) -> Self {
        Self {
            route,
            binding,
            phase: LeasedRoutePhase::Active,
            invalidation_owner: None,
            #[cfg(test)]
            hardwareless: false,
        }
    }

    fn phase(&self) -> LeasedRoutePhase {
        self.phase
    }

    fn invalidate(&mut self) -> Result<(), ProbeFinalizationError> {
        if self.phase != LeasedRoutePhase::Active {
            return Err(ProbeFinalizationError::WrongPhase);
        }
        self.invalidation_owner = Some(
            lock_route(&self.route)?
                .invalidate_for_teardown(&self.binding)
                .map_err(ProbeFinalizationError::Route)?,
        );
        self.phase = LeasedRoutePhase::Invalidated;
        Ok(())
    }

    fn record_final_ack(&mut self, ack: TerminalAck) -> Result<(), ProbeFinalizationError> {
        if self.phase != LeasedRoutePhase::Invalidated {
            return Err(ProbeFinalizationError::WrongPhase);
        }
        let mut route = lock_route(&self.route)?;
        match self.invalidation_owner {
            Some(OutputInvalidationOwner::RouteBarrier) => route.record_route_terminal(&self.binding, ack),
            Some(OutputInvalidationOwner::Binding) => route.record_final_ack(&self.binding, ack),
            None => return Err(ProbeFinalizationError::WrongPhase),
        }
        .map_err(ProbeFinalizationError::Route)?;
        self.phase = LeasedRoutePhase::FinalAcked;
        Ok(())
    }

    fn commit_terminal_proof_gap(&self) {
        let Ok(mut route) = lock_route(&self.route) else {
            return;
        };
        let _ = route.commit_binding_teardown_unproven(&self.binding);
    }

    fn record_terminal_outcome(&mut self, outcome: &TerminalOutcome) -> Result<(), OpenError> {
        // The software fixture owns no platform stream. Its hardware-release input
        // is synthetic; all binding/phase validation and completion remain here.
        #[cfg(test)]
        if self.hardwareless {
            return self.record_final_ack_for_test().map_err(probe_finalization_open_error);
        }

        let Some(finalization) = outcome.finalization() else {
            let primary = OpenError::StaleGeneration;
            self.commit_terminal_proof_gap();
            return Err(OpenError::Backend(OutputBackendError::new(format!(
                "output terminal proof is unavailable: {primary}"
            ))));
        };
        match self.record_final_ack(finalization.ack) {
            Ok(()) => Ok(()),
            Err(error) => {
                if matches!(
                    error,
                    ProbeFinalizationError::Route(OutputRouteError::TerminalNotAcknowledged)
                ) {
                    self.commit_terminal_proof_gap();
                }
                Err(probe_finalization_open_error(error))
            }
        }
    }

    #[cfg(test)]
    /// Hermetic owner-state transition only; this does not execute a CPAL
    /// callback or observe a real Sendspin TerminalAck. Task C T3 covers both.
    fn record_final_ack_for_test(&mut self) -> Result<(), ProbeFinalizationError> {
        if self.phase != LeasedRoutePhase::Invalidated {
            return Err(ProbeFinalizationError::WrongPhase);
        }
        let mut route = lock_route(&self.route)?;
        match self.invalidation_owner {
            Some(OutputInvalidationOwner::RouteBarrier) => {
                route.record_route_terminal_state_for_test(&self.binding, true, true)
            }
            Some(OutputInvalidationOwner::Binding) => route.record_final_ack_state_for_test(&self.binding),
            None => return Err(ProbeFinalizationError::WrongPhase),
        }
        .map_err(ProbeFinalizationError::Route)?;
        self.phase = LeasedRoutePhase::FinalAcked;
        Ok(())
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    fn capture_provenance<T>(
        &self,
        producer: impl FnOnce() -> Result<T, RendererOperationOutcome>,
    ) -> Result<T, ProbeFinalizationError> {
        if self.phase != LeasedRoutePhase::FinalAcked {
            return Err(ProbeFinalizationError::WrongPhase);
        }
        producer().map_err(ProbeFinalizationError::Renderer)
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    fn release_probe(&mut self) -> Result<(), ProbeFinalizationError> {
        self.release_cleanup()
    }

    fn release_cleanup(&mut self) -> Result<(), ProbeFinalizationError> {
        if self.phase != LeasedRoutePhase::FinalAcked {
            return Err(ProbeFinalizationError::WrongPhase);
        }
        let release = lock_route(&self.route)?
            .release(&self.binding)
            .map_err(ProbeFinalizationError::Route)?;
        self.phase = match (self.invalidation_owner, release) {
            (Some(OutputInvalidationOwner::RouteBarrier), _) => LeasedRoutePhase::RouteInvalidationReleased,
            (Some(OutputInvalidationOwner::Binding), OutputReleaseDisposition::RotationRequired) => {
                LeasedRoutePhase::LeaseReleased
            }
            (Some(OutputInvalidationOwner::Binding), OutputReleaseDisposition::NoRotation) => {
                LeasedRoutePhase::BindingReleased
            }
            (None, _) => return Err(ProbeFinalizationError::WrongPhase),
        };
        Ok(())
    }

    fn rotate(
        &mut self,
    ) -> Result<crate::music_player::actors::local_device::renderer_binding::RouteGeneration, ProbeFinalizationError>
    {
        if self.phase != LeasedRoutePhase::LeaseReleased {
            return Err(ProbeFinalizationError::WrongPhase);
        }
        let identity = self.binding.identity().clone();
        let generation = lock_route(&self.route)?
            .rotate(identity)
            .map_err(ProbeFinalizationError::Route)?;
        self.phase = LeasedRoutePhase::GenerationRotated;
        Ok(generation)
    }

    #[cfg(test)]
    fn cleanup_for_test(&mut self) -> Result<(), ProbeFinalizationError> {
        if self.phase == LeasedRoutePhase::Active {
            self.invalidate()?;
        }
        if self.phase == LeasedRoutePhase::Invalidated {
            self.record_final_ack_for_test()?;
        }
        if self.phase == LeasedRoutePhase::FinalAcked {
            self.release_cleanup()?;
        }
        if self.phase == LeasedRoutePhase::LeaseReleased {
            self.rotate()?;
        }
        Ok(())
    }
}

pub(crate) struct PreparedOutputLease {
    route: SharedOutputRoute,
    slot: OutputSlot,
    renderer: RendererOwner,
    scope: PlayerScope,
    policy_version: u64,
    #[cfg(test)]
    hardwareless: bool,
}

impl PreparedOutputLease {
    pub(super) fn route_generation(route: &SharedOutputRoute) -> Result<RouteGeneration, OpenError> {
        Ok(lock_route(route)?.generation())
    }

    pub(crate) fn prepare_scoped_with_limits(
        route: SharedOutputRoute,
        device: cpal::Device,
        limits: RendererQueueLimits,
        output_scope: RendererOutputScope,
        expected_generation: RouteGeneration,
    ) -> Result<Self, OpenError> {
        Self::prepare_inner(
            route,
            Some(device),
            limits,
            Some(output_scope),
            Some(expected_generation),
        )
    }

    #[cfg(test)]
    pub(crate) fn prepare_hardwareless(
        route: SharedOutputRoute,
        limits: RendererQueueLimits,
        output_scope: Option<RendererOutputScope>,
    ) -> Result<Self, OpenError> {
        Self::prepare_inner(route, None, limits, output_scope, None)
    }

    fn prepare_inner(
        route: SharedOutputRoute,
        device: Option<cpal::Device>,
        limits: RendererQueueLimits,
        output_scope: Option<RendererOutputScope>,
        expected_generation: Option<RouteGeneration>,
    ) -> Result<Self, OpenError> {
        let expected_identity = lock_route(&route)?.identity().clone();
        let policy_version = lock_route(&route)?.policy_snapshot().version;
        #[cfg(test)]
        let hardwareless = device.is_none();
        if let Some(device) = device.as_ref() {
            let actual_device_id = device
                .id()
                .map_err(|error| OpenError::Backend(OutputBackendError::new(error.to_string())))?;
            if !identity_matches_device(
                &expected_identity,
                &actual_device_id.host().to_string(),
                &actual_device_id.to_string(),
            ) {
                return Err(OpenError::IdentityMismatch);
            }
        }
        let renderer = RendererOwner::new(limits);
        let scope = renderer.mint_scope()?;
        let slot = {
            let mut owner = lock_route(&route)?;
            if expected_generation.is_some_and(|expected| expected != owner.generation()) {
                return Err(OpenError::StaleGeneration);
            }
            let binding = match output_scope {
                Some(output_scope) => owner.try_acquire_scoped(output_scope, scope).map_err(|error| {
                    let reason = classify_output_route_error(&error);
                    tracing::warn!(%error, ?reason, "scoped output route acquisition failed");
                    match reason {
                        OutputRouteFailureReason::StaleRouteGeneration => OpenError::StaleGeneration,
                        _ => map_route_error(error),
                    }
                })?,
                None => owner.try_acquire(scope).map_err(map_route_error)?,
            };
            owner
                .register_renderer(&binding, renderer.clone())
                .map_err(map_route_error)?;
            match owner.open_slot(&binding) {
                Ok(slot) => slot,
                Err(error) => {
                    let ack = renderer
                        .teardown(scope)
                        .finalization()
                        .expect("current unopened scope must finalize")
                        .ack;
                    let cleanup = if binding.output_scope().is_some() {
                        owner.cancel_unopened(&binding, ack).map(|_| owner.generation())
                    } else {
                        owner.cancel_unopened_and_rotate(&binding, ack)
                    };
                    return match cleanup {
                        Ok(_) => Err(map_route_error(error)),
                        Err(cleanup) => Err(cleanup_error(
                            "output slot open failed",
                            &error,
                            map_route_error(cleanup),
                        )),
                    };
                }
            }
        };
        Ok(Self {
            route,
            slot,
            renderer,
            scope,
            policy_version,
            #[cfg(test)]
            hardwareless,
        })
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> RouteGeneration {
        self.slot.binding().generation()
    }

    pub(crate) fn renderer(&self) -> &RendererOwner {
        &self.renderer
    }

    pub(crate) fn scope(&self) -> PlayerScope {
        self.scope
    }

    pub(crate) fn bind_synced_player<P: PreparedPlayer>(
        self,
        player: P,
    ) -> Result<LeasedSyncedOutput<P>, OutputOpenFailure> {
        if player.scope() != self.scope {
            let error = OpenError::StaleGeneration;
            return match self.cancel_unopened() {
                Ok(()) => Err(OutputOpenFailure::open(error)),
                Err(cleanup) => Err(OutputOpenFailure::cleanup(error, cleanup)),
            };
        }
        let renderer = self.renderer.clone();
        let scope = self.scope;
        let finalizer = LeasedRouteFinalizer::new(self.route, self.slot.binding().clone());
        #[cfg(test)]
        let finalizer = {
            let mut finalizer = finalizer;
            finalizer.hardwareless = self.hardwareless;
            finalizer
        };
        let mut output = LeasedSyncedOutput {
            finalizer,
            player,
            renderer,
            scope,
            terminal_watch: None,
        };
        if let Err(primary) = observe_prepared_output_route(
            &output.finalizer.route,
            &output.finalizer.binding,
            &output.renderer,
            output.scope,
            self.policy_version,
            #[cfg(test)]
            self.hardwareless,
        ) {
            return match output.teardown() {
                Ok(_) => Err(OutputOpenFailure::open(primary)),
                Err(cleanup) => Err(OutputOpenFailure::cleanup(primary, cleanup)),
            };
        }
        Ok(output)
    }

    pub(crate) fn cancel_unopened(self) -> Result<(), OpenError> {
        let ack = self
            .renderer
            .teardown(self.scope)
            .finalization()
            .expect("current unopened scope must finalize")
            .ack;
        let mut route = lock_route(&self.route)?;
        if self.slot.binding().output_scope().is_some() {
            route
                .cancel_unopened(self.slot.binding(), ack)
                .map_err(map_route_error)?;
        } else {
            route
                .cancel_unopened_and_rotate(self.slot.binding(), ack)
                .map_err(map_route_error)?;
        }
        Ok(())
    }

    pub(crate) fn cleanup_failed_player_open(self) -> Result<(), OpenError> {
        let ack = self
            .renderer
            .teardown(self.scope)
            .finalization()
            .expect("current failed-open scope must finalize")
            .ack;
        let mut route = lock_route(&self.route)?;
        if ack.stream_released() || ack.callback_stopped() {
            if let Err(error) = route.invalidate(self.slot.binding()) {
                if !matches!(
                    error,
                    OutputRouteError::IdentityMismatch
                        | OutputRouteError::StaleGeneration
                        | OutputRouteError::StaleLease
                ) {
                    let _ = route.commit_binding_teardown_unproven(self.slot.binding());
                }
                return Err(map_route_error(error));
            }
            if self.slot.binding().output_scope().is_some() {
                if let Err(error) = route.record_final_ack(self.slot.binding(), ack) {
                    if !matches!(
                        error,
                        OutputRouteError::IdentityMismatch
                            | OutputRouteError::StaleGeneration
                            | OutputRouteError::StaleLease
                    ) {
                        let _ = route.commit_binding_teardown_unproven(self.slot.binding());
                    }
                    return Err(map_route_error(error));
                }
                if let Err(error) = route.release(self.slot.binding()) {
                    if !matches!(
                        error,
                        OutputRouteError::IdentityMismatch
                            | OutputRouteError::StaleGeneration
                            | OutputRouteError::StaleLease
                    ) {
                        let _ = route.commit_binding_teardown_unproven(self.slot.binding());
                    }
                    return Err(map_route_error(error));
                }
            } else {
                route
                    .complete_terminal_and_rotate(self.slot.binding(), ack)
                    .map_err(map_route_error)?;
            }
        } else {
            if self.slot.binding().output_scope().is_some() {
                route
                    .cancel_unopened(self.slot.binding(), ack)
                    .map_err(map_route_error)?;
            } else {
                route
                    .cancel_unopened_and_rotate(self.slot.binding(), ack)
                    .map_err(map_route_error)?;
            }
        }
        Ok(())
    }
}

pub(crate) trait PreparedPlayer {
    fn scope(&self) -> PlayerScope;
    fn teardown(&self) -> TerminalOutcome;
}
impl PreparedPlayer for SyncedPlayer {
    fn scope(&self) -> PlayerScope {
        self.scope()
    }
    fn teardown(&self) -> TerminalOutcome {
        self.teardown()
    }
}
#[cfg(test)]
pub(crate) struct HardwarelessPlayer {
    pub(crate) renderer: RendererOwner,
    pub(crate) scope: PlayerScope,
}
#[cfg(test)]
impl PreparedPlayer for HardwarelessPlayer {
    fn scope(&self) -> PlayerScope {
        self.scope
    }
    fn teardown(&self) -> TerminalOutcome {
        self.renderer.teardown(self.scope)
    }
}

pub(crate) struct LeasedSyncedOutput<P: PreparedPlayer = SyncedPlayer> {
    finalizer: LeasedRouteFinalizer,
    player: P,
    renderer: RendererOwner,
    scope: PlayerScope,
    terminal_watch: Option<RendererTerminalWatch>,
}

impl LeasedSyncedOutput {
    pub(crate) fn arm_scheduled_start(&self, start_at_zone_us: i64) -> sendspin::audio::ScheduledArmOutcome {
        self.with_active_binding(|| self.player.arm_scheduled_start(start_at_zone_us))
            .unwrap_or(sendspin::audio::ScheduledArmOutcome::Closed)
    }
    pub(crate) fn renderer_fault(&self) -> Option<sendspin::audio::RendererFault> {
        self.renderer.health(self.scope).ok().and_then(|health| health.fault())
    }

    pub(super) fn install_terminal_watch(
        &mut self,
        device_stream_format: crate::music_player::quality::DeviceStreamFormat,
        signal: Arc<super::pcm::RendererInputSignal>,
        source: super::diagnostics::SourceDiagnostics,
        on_terminal: std::sync::Arc<dyn Fn(RendererTerminalObservation) + Send + Sync>,
    ) {
        self.watch_with_diagnostics(
            super::diagnostics::PlayerDiagnostics::new(&self.player, Some(device_stream_format), Some(source)),
            signal,
            on_terminal,
        );
    }

    pub(crate) fn player(&self) -> &SyncedPlayer {
        &self.player
    }

    pub(crate) fn renderer(&self) -> &RendererOwner {
        &self.renderer
    }

    pub(crate) fn set_device_delay(&self, delay_ms: f64) -> Result<ReanchorRequired, DeviceDelayApplyError> {
        apply_device_delay(
            &self.finalizer.route,
            &self.finalizer.binding,
            delay_ms,
            |scope, delay| {
                debug_assert_eq!(scope, self.player.scope());
                self.player.set_device_delay(delay)
            },
        )
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_binding(&self) -> RendererBinding {
        self.finalizer.binding.clone()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_apply_delay_with_binding(
        &self,
        binding: &RendererBinding,
        delay_ms: f64,
    ) -> Result<ReanchorRequired, DeviceDelayApplyError> {
        apply_device_delay(&self.finalizer.route, binding, delay_ms, |scope, delay| {
            debug_assert_eq!(scope, self.player.scope());
            self.player.set_device_delay(delay)
        })
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_invalidate(&mut self) -> Result<(), ProbeFinalizationError> {
        self.finalizer.invalidate()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_teardown_to_final_ack(&mut self) -> Result<TerminalOutcome, ProbeFinalizationError> {
        if self.finalizer.phase() != LeasedRoutePhase::Invalidated {
            return Err(ProbeFinalizationError::WrongPhase);
        }
        let outcome = self.player.teardown();
        let ack = outcome.finalization().ok_or(ProbeFinalizationError::WrongPhase)?.ack;
        self.finalizer.record_final_ack(ack)?;
        Ok(outcome)
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_capture_final_provenance(
        &mut self,
    ) -> Result<sendspin::audio::OutputTimestampEvidenceSnapshot, ProbeFinalizationError> {
        self.finalizer
            .capture_provenance(|| self.player.renderer_health().map(|health| health.output_timestamps()))
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_release_lease(&mut self) -> Result<(), ProbeFinalizationError> {
        self.finalizer.release_probe()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_rotate_generation(
        &mut self,
    ) -> Result<crate::music_player::actors::local_device::renderer_binding::RouteGeneration, ProbeFinalizationError>
    {
        self.finalizer.rotate()
    }
}

impl<P: PreparedPlayer> LeasedSyncedOutput<P> {
    pub(crate) fn with_active_binding<T>(&self, action: impl FnOnce() -> T) -> Option<T> {
        let route = self.finalizer.route.lock().ok()?;
        if !route.binding_is_active(&self.finalizer.binding) || route.policy_snapshot().headphones_disconnected {
            return None;
        }
        Some(action())
    }

    pub(crate) fn watch_with_diagnostics(
        &mut self,
        player: super::diagnostics::PlayerDiagnostics,
        signal: Arc<super::pcm::RendererInputSignal>,
        on_terminal: Arc<dyn Fn(RendererTerminalObservation) + Send + Sync>,
    ) {
        let reporter = SyncDiagnosticReporter::new(
            player,
            self.finalizer.binding.output_scope().cloned(),
            signal,
            self.renderer.clone(),
            self.scope,
        );
        self.terminal_watch = Some(RendererTerminalWatch::spawn(
            self.renderer.clone(),
            self.scope,
            Some(reporter),
            on_terminal,
        ));
    }
    pub(crate) fn teardown(&mut self) -> Result<TerminalOutcome, OpenError> {
        if let Some(mut watch) = self.terminal_watch.take() {
            watch.cancel();
        }
        if matches!(
            self.finalizer.phase(),
            LeasedRoutePhase::GenerationRotated
                | LeasedRoutePhase::BindingReleased
                | LeasedRoutePhase::RouteInvalidationReleased
        ) {
            return Ok(self.player.teardown());
        }
        if self.finalizer.phase() == LeasedRoutePhase::Active {
            self.finalizer.invalidate().map_err(probe_finalization_open_error)?;
        }
        let outcome = self.player.teardown();
        if self.finalizer.phase() == LeasedRoutePhase::Invalidated {
            self.finalizer.record_terminal_outcome(&outcome)?;
        }
        if self.finalizer.phase() == LeasedRoutePhase::FinalAcked {
            self.finalizer
                .release_cleanup()
                .map_err(probe_finalization_open_error)?;
        }
        if self.finalizer.phase() == LeasedRoutePhase::LeaseReleased {
            self.finalizer.rotate().map_err(probe_finalization_open_error)?;
        }
        Ok(outcome)
    }
}

#[cfg(test)]
pub(crate) fn finalize_terminal_outcome_for_test(
    route: SharedOutputRoute,
    binding: RendererBinding,
    outcome: &TerminalOutcome,
) -> Result<(), OpenError> {
    let mut finalizer = LeasedRouteFinalizer::new(route, binding);
    finalizer.invalidate().map_err(probe_finalization_open_error)?;
    finalizer.record_terminal_outcome(outcome)
}

impl<P: PreparedPlayer> Drop for LeasedSyncedOutput<P> {
    fn drop(&mut self) {
        if let Err(error) = self.teardown() {
            tracing::error!(error = %error, "leased synced output cleanup failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn precise_media_boundary_terminal_watch_does_not_infer_time_from_consumption() {
        for fault in [
            None,
            Some(sendspin::audio::RendererFault::CallbackFailed),
            Some(sendspin::audio::RendererFault::OutputInvalidated),
        ] {
            let renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 8).unwrap());
            let scope = renderer.mint_scope().unwrap();
            assert!(matches!(
                renderer.enqueue(scope, 4),
                sendspin::audio::EnqueueOutcome::Accepted { .. }
            ));
            assert_eq!(renderer.consume(scope, 3), RendererOperationOutcome::Applied);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut watch = RendererTerminalWatch::spawn(
                renderer.clone(),
                scope,
                None,
                Arc::new(move |consumed| {
                    let _ = tx.send(consumed);
                }),
            );
            let outcome = match fault {
                Some(fault) => renderer.fault(scope, fault),
                None => renderer.close(scope),
            };
            assert_eq!(outcome, RendererOperationOutcome::Applied);
            let consumed = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv()).await;
            watch.cancel();
            assert_eq!(
                consumed.unwrap(),
                Some(RendererTerminalObservation {
                    boundary_us: None,
                    fault
                })
            );
            assert_eq!(renderer.consumed_frames(scope), Ok(3));
        }
    }
    use crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity;

    fn route() -> SharedOutputRoute {
        OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids(
            "wasapi",
            "stable-device",
        ))
    }

    #[test]
    fn negotiated_format_cannot_attach_to_a_new_generation_of_the_same_route() {
        use crate::music_player::types::StreamExecutionTuple;

        let route = route();
        let negotiated_generation = PreparedOutputLease::route_generation(&route).unwrap();
        let current_generation = {
            let mut owner = route.lock().unwrap();
            let identity = owner.identity().clone();
            owner.advance_available_generation(identity).unwrap()
        };
        let limits = RendererQueueLimits::new(8, 2, 8).unwrap();
        let scope = RendererOutputScope::precise_for_test(
            "zone",
            "stable-device",
            StreamExecutionTuple::new(uuid::Uuid::new_v4(), 1, 0),
        );
        assert!(matches!(
            PreparedOutputLease::prepare_inner(
                route.clone(),
                None,
                limits,
                Some(scope.clone()),
                Some(negotiated_generation),
            ),
            Err(OpenError::StaleGeneration)
        ));
        let prepared =
            PreparedOutputLease::prepare_inner(route, None, limits, Some(scope), Some(current_generation)).unwrap();
        assert_eq!(prepared.generation(), current_generation);
        prepared.cancel_unopened().unwrap();
    }

    #[test]
    fn canonical_identity_requires_both_host_and_full_device_id() {
        let expected = CanonicalOutputIdentity::from_authoritative_ids("WASAPI", "WASAPI:stable-device");
        assert!(identity_matches_device(&expected, "WASAPI", "WASAPI:stable-device"));
        assert!(!identity_matches_device(&expected, "ASIO", "WASAPI:stable-device"));
        assert!(!identity_matches_device(&expected, "WASAPI", "WASAPI:other-device"));
    }

    #[test]
    fn delay_update_validates_binding_and_value_before_actuator_mutation() {
        let route = route();
        let renderer = RendererOwner::new(RendererQueueLimits::new(1, 1, 1).unwrap());
        let scope = renderer.mint_scope().unwrap();
        let binding = route.lock().unwrap().try_acquire(scope).unwrap();
        let calls = std::cell::Cell::new(0);
        assert!(!route.lock().unwrap().callback_is_current(&binding));

        assert!(matches!(
            apply_device_delay(&route, &binding, f64::NAN, |_, _| {
                calls.set(calls.get() + 1);
                ReanchorRequired
            }),
            Err(DeviceDelayApplyError::Delay(DeviceDelayError::NonFinite))
        ));
        assert_eq!(calls.get(), 0);

        let outcome = apply_device_delay(&route, &binding, 5000.0, |actuator_scope, delay| {
            assert_eq!(actuator_scope, scope);
            assert_eq!(delay.get(), 5000.0);
            assert!(
                route.try_lock().is_err(),
                "route authority must remain held through actuator mutation"
            );
            calls.set(calls.get() + 1);
            ReanchorRequired
        });
        assert!(outcome.is_ok());
        assert_eq!(calls.get(), 1);
        assert!(!route.lock().unwrap().callback_is_current(&binding));

        route.lock().unwrap().invalidate(&binding).unwrap();
        assert!(matches!(
            apply_device_delay(&route, &binding, 10.0, |_, _| {
                calls.set(calls.get() + 1);
                ReanchorRequired
            }),
            Err(DeviceDelayApplyError::Route(OpenError::StaleGeneration))
        ));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn unopened_failure_releases_exact_lease_before_same_identity_reopen() {
        let route = route();
        let renderer = RendererOwner::new(RendererQueueLimits::new(1, 1, 1).unwrap());
        let scope = renderer.mint_scope().unwrap();
        let binding = route.lock().unwrap().try_acquire(scope).unwrap();
        let ack = renderer.teardown(scope).finalization().unwrap().ack;
        assert!(!ack.stream_released());
        assert!(!ack.callback_stopped());

        let mut owner = route.lock().unwrap();
        owner.cancel_unopened(&binding, ack).unwrap();
        let identity = owner.identity().clone();
        assert_eq!(owner.rotate(identity).unwrap().get(), 2);
        let next_scope = renderer.mint_scope().unwrap();
        assert_ne!(next_scope, scope);
        assert!(owner.try_acquire(next_scope).is_ok());
    }

    #[cfg(feature = "sync-gate0-probe")]
    #[test]
    fn sync_gate0_probe_unsupported_cleanup_guard_releases_route_on_early_return() {
        let route = route();
        let renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let scope = renderer.mint_scope().unwrap();
        let binding = route.lock().unwrap().try_acquire(scope).unwrap();
        let guard = UnsupportedOutputCleanupGuard {
            route: route.clone(),
            binding,
            renderer: renderer.clone(),
            scope,
            active: true,
        };

        let failure: Result<(), OpenError> = (|| {
            let _guard = guard;
            Err(OpenError::Backend(OutputBackendError::new(
                "injected unsupported probe failure",
            )))
        })();
        assert!(failure.is_err());

        let mut owner = route.lock().unwrap();
        assert_eq!(owner.generation().get(), 2);
        let next_scope = renderer.mint_scope().unwrap();
        assert!(owner.try_acquire(next_scope).is_ok());
    }

    #[test]
    fn route_errors_map_to_public_open_error_variants() {
        assert_eq!(
            map_route_error(OutputRouteError::LeaseUnavailable),
            OpenError::LeaseUnavailable
        );
        assert_eq!(
            map_route_error(OutputRouteError::IdentityMismatch),
            OpenError::IdentityMismatch
        );
        assert_eq!(
            map_route_error(OutputRouteError::StaleGeneration),
            OpenError::StaleGeneration
        );
        assert_eq!(
            map_route_error(OutputRouteError::StaleLease),
            OpenError::StaleGeneration
        );
    }

    fn staged_finalizer() -> (
        SharedOutputRoute,
        RendererOwner,
        PlayerScope,
        RendererBinding,
        LeasedRouteFinalizer,
    ) {
        let route = route();
        let renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let scope = renderer.mint_scope().unwrap();
        let binding = route.lock().unwrap().try_acquire(scope).unwrap();
        let finalizer = LeasedRouteFinalizer::new(route.clone(), binding.clone());
        (route, renderer, scope, binding, finalizer)
    }

    #[test]
    fn sync_gate0_integration_provenance_snapshot_read_and_release_do_not_own_lifecycle() {
        let (route, renderer, scope, binding, mut finalizer) = staged_finalizer();
        finalizer.invalidate().unwrap();
        finalizer.record_final_ack_for_test().unwrap();
        let generation = route.lock().unwrap().generation();

        let first = finalizer
            .capture_provenance(|| Ok(renderer.health(scope).unwrap().output_timestamps()))
            .unwrap();
        let second = finalizer
            .capture_provenance(|| Ok(renderer.health(scope).unwrap().output_timestamps()))
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(finalizer.phase(), LeasedRoutePhase::FinalAcked);
        assert_eq!(route.lock().unwrap().generation(), generation);
        assert_eq!(route.lock().unwrap().validate_binding(&binding), Ok(()));

        finalizer.release_probe().unwrap();
        assert_eq!(finalizer.phase(), LeasedRoutePhase::LeaseReleased);
        assert_eq!(finalizer.rotate().unwrap().get(), generation.get() + 1);

        let (route, _, _, _, mut without_diagnostic) = staged_finalizer();
        without_diagnostic.invalidate().unwrap();
        without_diagnostic.record_final_ack_for_test().unwrap();
        without_diagnostic.release_probe().unwrap();
        without_diagnostic.rotate().unwrap();
        assert_eq!(route.lock().unwrap().generation().get(), 2);
    }

    #[test]
    fn probe_staged_teardown_rejects_capture_before_final_ack() {
        let (route, renderer, scope, binding, finalizer) = staged_finalizer();
        let generation = route.lock().unwrap().generation();
        assert_eq!(
            finalizer.capture_provenance(|| Ok(renderer.health(scope).unwrap().output_timestamps())),
            Err(ProbeFinalizationError::WrongPhase)
        );
        assert_eq!(finalizer.phase(), LeasedRoutePhase::Active);
        assert_eq!(route.lock().unwrap().generation(), generation);
        assert_eq!(route.lock().unwrap().validate_binding(&binding), Ok(()));
    }

    #[test]
    fn probe_staged_teardown_rejects_duplicate_and_out_of_order_edges_without_mutation() {
        let (route, renderer, scope, binding, mut finalizer) = staged_finalizer();
        let initial_generation = route.lock().unwrap().generation();

        assert_eq!(
            finalizer.record_final_ack_for_test(),
            Err(ProbeFinalizationError::WrongPhase)
        );
        assert_eq!(finalizer.release_probe(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(finalizer.rotate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(finalizer.phase(), LeasedRoutePhase::Active);
        assert_eq!(route.lock().unwrap().generation(), initial_generation);
        assert_eq!(route.lock().unwrap().validate_binding(&binding), Ok(()));

        finalizer.invalidate().unwrap();
        assert_eq!(finalizer.invalidate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(
            finalizer.capture_provenance(|| Ok(renderer.health(scope).unwrap().output_timestamps())),
            Err(ProbeFinalizationError::WrongPhase)
        );
        assert_eq!(finalizer.release_probe(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(finalizer.rotate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(finalizer.phase(), LeasedRoutePhase::Invalidated);
        assert_eq!(route.lock().unwrap().generation(), initial_generation);
        assert_eq!(route.lock().unwrap().validate_binding(&binding), Ok(()));

        finalizer.record_final_ack_for_test().unwrap();
        assert_eq!(finalizer.invalidate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(
            finalizer.record_final_ack_for_test(),
            Err(ProbeFinalizationError::WrongPhase)
        );
        assert_eq!(finalizer.rotate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(finalizer.phase(), LeasedRoutePhase::FinalAcked);
        assert_eq!(route.lock().unwrap().generation(), initial_generation);
        assert_eq!(route.lock().unwrap().validate_binding(&binding), Ok(()));

        finalizer
            .capture_provenance(|| Ok(renderer.health(scope).unwrap().output_timestamps()))
            .unwrap();
        assert_eq!(finalizer.invalidate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(
            finalizer.record_final_ack_for_test(),
            Err(ProbeFinalizationError::WrongPhase)
        );
        assert_eq!(finalizer.rotate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(finalizer.phase(), LeasedRoutePhase::FinalAcked);
        assert_eq!(route.lock().unwrap().generation(), initial_generation);
        assert_eq!(route.lock().unwrap().validate_binding(&binding), Ok(()));

        finalizer.release_probe().unwrap();
        assert_eq!(finalizer.invalidate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(
            finalizer.record_final_ack_for_test(),
            Err(ProbeFinalizationError::WrongPhase)
        );
        assert_eq!(finalizer.release_probe(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(
            finalizer.capture_provenance(|| Ok(renderer.health(scope).unwrap().output_timestamps())),
            Err(ProbeFinalizationError::WrongPhase)
        );
        assert_eq!(route.lock().unwrap().generation(), initial_generation);
        assert_eq!(finalizer.rotate().unwrap().get(), initial_generation.get() + 1);
        assert_eq!(finalizer.rotate(), Err(ProbeFinalizationError::WrongPhase));
        assert_eq!(finalizer.phase(), LeasedRoutePhase::GenerationRotated);
        assert_eq!(route.lock().unwrap().generation().get(), initial_generation.get() + 1);
        assert_eq!(
            route.lock().unwrap().validate_binding(&binding),
            Err(OutputRouteError::StaleGeneration)
        );
    }

    #[test]
    fn probe_staged_teardown_releases_before_rotate_and_fences_old_binding() {
        let (route, renderer, scope, binding, mut finalizer) = staged_finalizer();
        finalizer.invalidate().unwrap();
        finalizer.record_final_ack_for_test().unwrap();
        finalizer
            .capture_provenance(|| Ok(renderer.health(scope).unwrap().output_timestamps()))
            .unwrap();
        finalizer.release_probe().unwrap();
        assert_eq!(finalizer.phase(), LeasedRoutePhase::LeaseReleased);
        assert_eq!(finalizer.rotate().unwrap().get(), 2);
        assert_eq!(finalizer.phase(), LeasedRoutePhase::GenerationRotated);
        assert_eq!(
            route.lock().unwrap().validate_binding(&binding),
            Err(OutputRouteError::StaleGeneration)
        );
    }

    #[test]
    fn probe_staged_teardown_drop_recovers_each_partial_phase() {
        struct DropRecovery {
            finalizer: Option<LeasedRouteFinalizer>,
            recovered: std::sync::Arc<std::sync::atomic::AtomicBool>,
        }

        impl Drop for DropRecovery {
            fn drop(&mut self) {
                let recovered = self
                    .finalizer
                    .as_mut()
                    .is_some_and(|finalizer| finalizer.cleanup_for_test().is_ok());
                self.recovered.store(recovered, std::sync::atomic::Ordering::SeqCst);
            }
        }

        for stop_after in 0..=4 {
            let (route, renderer, scope, _, mut finalizer) = staged_finalizer();
            if stop_after >= 1 {
                finalizer.invalidate().unwrap();
            }
            if stop_after >= 2 {
                finalizer.record_final_ack_for_test().unwrap();
            }
            if stop_after >= 3 {
                finalizer
                    .capture_provenance(|| Ok(renderer.health(scope).unwrap().output_timestamps()))
                    .unwrap();
            }
            if stop_after >= 4 {
                finalizer.release_probe().unwrap();
            }
            let recovered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            drop(DropRecovery {
                finalizer: Some(finalizer),
                recovered: std::sync::Arc::clone(&recovered),
            });
            assert!(recovered.load(std::sync::atomic::Ordering::SeqCst));
            let next_renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
            let next_scope = next_renderer.mint_scope().unwrap();
            assert!(
                route.lock().unwrap().try_acquire(next_scope).is_ok(),
                "cleanup must recover partial phase {stop_after}"
            );
        }
    }
}
