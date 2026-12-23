use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bevy::{
    app::{App, Update},
    ecs::{
        schedule::{IntoScheduleConfigs, SystemSet},
        system::{Res, ResMut},
    },
    prelude::{Resource, World},
};
use lianyin_share::{
    frontend_wake::FrontendWakeHandle,
    structs::{emit::Emt, lifecycle::AppLifecycle, music::MusicId, player_state::PlayerState},
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, error, info, warn};

use crate::ui::playback_display_clock::PlaybackDisplayClockSet;
use crate::{
    lifecycle::GuiLifecycleState,
    plugin::window_power::DesktopWindowPowerState,
    ui::playback_projection::bootstrap::{
        StaleGatedRealtimePlayerStateGate, apply_stale_gated_realtime_player_state_to_world,
    },
};

const MAX_RECORDED_WAKE_SOURCES: usize = 32;
const RESTORE_CALIBRATION_TTL: Duration = Duration::from_secs(2);

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DesktopWakeSource {
    DesktopMediaEvent,
    DesktopMediaBootstrapResult,
    EmitPlayerStateChanged,
    EmitControlAuthorityChanged,
    LatestPlaybackPublished,
    DisplayInvalidated,
    EmitCurrentMetadataUpdated,
    EmitCurrentCoverDownloaded,
    EmitAppLifecycleActivated,
    EmitAppLifecycleShuttingDown,
    EmitBlockingStartupError,
    EmitContextBootstrap,
    RestoreCalibration,
    TerminalCtrlC,
    CallbackRegisteredFlush,
}

/// Wake only after the accepted publication is readable by the GUI. The bus
/// retains another drain opportunity if publication races the current frame.
pub(crate) struct LatestPlaybackWake {
    handle: DesktopWakeBusHandle,
    views: crate::playback_ingress::interests::ZoneInterestPublisher,
}

impl LatestPlaybackWake {
    pub(crate) fn display_invalidated(&self) {
        self.handle.request_wake(DesktopWakeSource::DisplayInvalidated);
    }
    pub(crate) fn new(
        handle: DesktopWakeBusHandle,
        views: crate::playback_ingress::interests::ZoneInterestPublisher,
    ) -> Self {
        Self { handle, views }
    }

    pub(crate) fn published(
        &self,
        before: &crate::playback_state::PlaybackFacts,
        after: &crate::playback_state::PlaybackFacts,
        completion: bool,
    ) {
        let current_changed = before.effective_current_target() != after.effective_current_target()
            || before.effective_current_state() != after.effective_current_state()
            || before.effective_current_hydration_state() != after.effective_current_hydration_state()
            || before.current_playback_guard() != after.current_playback_guard()
            || after.effective_current_zone_id().is_some_and(|zone| {
                before.zone_sync_snapshot(zone) != after.zone_sync_snapshot(zone)
                    || before.zone_authority_summary(zone) != after.zone_authority_summary(zone)
            });
        let displayed_changed = after
            .changed_observation_targets(before)
            .iter()
            .any(|target| after.effective_current_target() == Some(target) || self.views.displays(target))
            || before.zone_roster != after.zone_roster && self.views.has_displayed_views();
        if completion || current_changed || displayed_changed {
            self.handle.request_wake(DesktopWakeSource::LatestPlaybackPublished);
        }
    }
}

#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DesktopWakeSet {
    BeginDrain,
    RestoreCalibrationApply,
    CompleteDrain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DesktopWakeDrainSnapshot {
    pub requested_generation: u64,
    pub delivered_generation: u64,
}

#[cfg(test)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DesktopWakeBusSnapshot {
    pub requested_generation: u64,
    pub delivered_generation: u64,
    pub drained_generation: u64,
    pub in_flight: bool,
    pub last_sources: Vec<DesktopWakeSource>,
    pub callback_registered: bool,
}

#[derive(Debug, Default)]
struct DesktopWakeBusInner {
    requested_generation: u64,
    delivered_generation: u64,
    drained_generation: u64,
    in_flight: bool,
    last_sources: Vec<DesktopWakeSource>,
    callback_registered: bool,
}

#[derive(Resource, Clone, Debug)]
pub(crate) struct DesktopWakeBus {
    frontend_wake: FrontendWakeHandle,
    inner: Arc<Mutex<DesktopWakeBusInner>>,
}

#[derive(Clone, Debug)]
pub(crate) struct DesktopWakeBusHandle {
    frontend_wake: FrontendWakeHandle,
    inner: Arc<Mutex<DesktopWakeBusInner>>,
}

impl DesktopWakeBus {
    pub(crate) fn new(frontend_wake: FrontendWakeHandle) -> Self {
        Self {
            frontend_wake,
            inner: Arc::new(Mutex::new(DesktopWakeBusInner::default())),
        }
    }

    pub(crate) fn handle(&self) -> DesktopWakeBusHandle {
        DesktopWakeBusHandle {
            frontend_wake: self.frontend_wake.clone(),
            inner: self.inner.clone(),
        }
    }

    pub(crate) fn register_callback<F>(&self, callback: F)
    where
        F: Fn() -> Result<(), String> + Send + Sync + 'static,
    {
        if let Err(error) = self.frontend_wake.register(callback) {
            warn!(reason = %error, "desktop wake callback registration failed");
            return;
        }
        match self.inner.lock() {
            Ok(mut inner) => {
                inner.callback_registered = true;
                if inner.requested_generation > inner.drained_generation && !inner.in_flight {
                    record_wake_source(&mut inner, DesktopWakeSource::CallbackRegisteredFlush);
                }
            }
            Err(error) => {
                warn!(reason = %error, "desktop wake bus lock poisoned during callback registration");
                return;
            }
        }
        self.handle()
            .deliver_pending(DesktopWakeSource::CallbackRegisteredFlush);
    }

    pub(crate) fn begin_update_drain(&self) -> DesktopWakeDrainSnapshot {
        let Ok(inner) = self.inner.lock() else {
            warn!("desktop wake bus lock poisoned while beginning drain");
            return DesktopWakeDrainSnapshot {
                requested_generation: 0,
                delivered_generation: 0,
            };
        };
        DesktopWakeDrainSnapshot {
            requested_generation: inner.requested_generation,
            delivered_generation: inner.delivered_generation,
        }
    }

    pub(crate) fn callback_registered(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.callback_registered)
            .unwrap_or(false)
    }

    pub(crate) fn complete_update_drain(&self, drain: DesktopWakeDrainSnapshot) {
        let next_source = match self.inner.lock() {
            Ok(mut inner) => {
                inner.drained_generation = inner.drained_generation.max(drain.requested_generation);
                inner.delivered_generation = inner.delivered_generation.max(inner.drained_generation);
                if inner.delivered_generation <= inner.drained_generation {
                    inner.in_flight = false;
                }
                inner
                    .last_sources
                    .last()
                    .copied()
                    .unwrap_or(DesktopWakeSource::CallbackRegisteredFlush)
            }
            Err(error) => {
                warn!(reason = %error, "desktop wake bus lock poisoned while completing drain");
                return;
            }
        };
        if self.handle().deliver_pending(next_source) {
            debug!(
                wake_source = ?next_source,
                drain_requested_generation = drain.requested_generation,
                drain_delivered_generation = drain.delivered_generation,
                "desktop wake delivered after drain"
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> DesktopWakeBusSnapshot {
        let inner = self.inner.lock().expect("desktop wake bus lock should not be poisoned");
        DesktopWakeBusSnapshot {
            requested_generation: inner.requested_generation,
            delivered_generation: inner.delivered_generation,
            drained_generation: inner.drained_generation,
            in_flight: inner.in_flight,
            last_sources: inner.last_sources.clone(),
            callback_registered: inner.callback_registered,
        }
    }
}

impl DesktopWakeBusHandle {
    pub(crate) fn request_wake(&self, source: DesktopWakeSource) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(error) => {
                warn!(wake_source = ?source, reason = %error, "desktop wake bus lock poisoned while requesting wake");
                return;
            }
        };
        inner.requested_generation = inner.requested_generation.saturating_add(1);
        record_wake_source(&mut inner, source);
        let should_deliver = !inner.in_flight;
        drop(inner);

        if should_deliver {
            self.deliver_pending(source);
        }
    }

    fn deliver_pending(&self, source: DesktopWakeSource) -> bool {
        let delivery = match self.inner.lock() {
            Ok(mut inner) => {
                if inner.in_flight || inner.requested_generation <= inner.delivered_generation {
                    return false;
                }
                inner.in_flight = true;
                WakeDeliveryAttempt {
                    requested_generation: inner.requested_generation,
                    drained_generation: inner.drained_generation,
                    coalesced_count: inner.requested_generation.saturating_sub(inner.drained_generation),
                    callback_registered: inner.callback_registered,
                }
            }
            Err(error) => {
                warn!(wake_source = ?source, reason = %error, "desktop wake bus lock poisoned while delivering wake");
                return false;
            }
        };

        match self.frontend_wake.wake() {
            Ok(()) => {
                match self.inner.lock() {
                    Ok(mut inner) => {
                        inner.delivered_generation = inner.delivered_generation.max(delivery.requested_generation);
                    }
                    Err(error) => {
                        warn!(wake_source = ?source, reason = %error, "desktop wake bus lock poisoned after wake delivery");
                    }
                }
                debug!(
                    wake_source = ?source,
                    requested_generation = delivery.requested_generation,
                    drained_generation = delivery.drained_generation,
                    coalesced_count = delivery.coalesced_count,
                    "desktop wake delivered"
                );
                true
            }
            Err(reason) => {
                let (retry_source, should_retry) = match self.inner.lock() {
                    Ok(mut inner) => {
                        if inner.delivered_generation < delivery.requested_generation {
                            inner.in_flight = false;
                        }
                        if inner.requested_generation > delivery.requested_generation {
                            (inner.last_sources.last().copied().unwrap_or(source), true)
                        } else {
                            (source, false)
                        }
                    }
                    Err(error) => {
                        warn!(wake_source = ?source, reason = %error, "desktop wake bus lock poisoned after wake delivery failure");
                        (source, false)
                    }
                };
                warn!(
                    wake_source = ?source,
                    requested_generation = delivery.requested_generation,
                    drained_generation = delivery.drained_generation,
                    coalesced_count = delivery.coalesced_count,
                    reason = %reason,
                    callback_registered = delivery.callback_registered,
                    "desktop wake delivery failed; request remains retryable"
                );
                if should_retry {
                    let _ = self.deliver_pending(retry_source);
                }
                false
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct WakeDeliveryAttempt {
    requested_generation: u64,
    drained_generation: u64,
    coalesced_count: u64,
    callback_registered: bool,
}

fn record_wake_source(inner: &mut DesktopWakeBusInner, source: DesktopWakeSource) {
    inner.last_sources.push(source);
    if inner.last_sources.len() > MAX_RECORDED_WAKE_SOURCES {
        let overflow = inner.last_sources.len() - MAX_RECORDED_WAKE_SOURCES;
        inner.last_sources.drain(0..overflow);
    }
}

#[derive(Resource, Debug, Default)]
pub(crate) struct DesktopWakeDrainState {
    current: Option<DesktopWakeDrainSnapshot>,
}

#[derive(Debug, Clone)]
pub(crate) struct RestoreCalibrationResolved {
    pub generation: u64,
    pub started_zone_id: String,
    pub started_authority_revision: u64,
    pub baseline_realtime_version: Option<u64>,
    pub hidden_duration: Duration,
    pub requested_at: Instant,
    pub state: PlayerState,
    pub received_at: Instant,
}

#[derive(Resource, Clone, Debug, Default)]
pub(crate) struct RestoreCalibrationQueue {
    inner: Arc<Mutex<VecDeque<RestoreCalibrationResolved>>>,
}

impl RestoreCalibrationQueue {
    pub(crate) fn push_restore_calibration_resolved(&self, resolved: RestoreCalibrationResolved) {
        match self.inner.lock() {
            Ok(mut inner) => {
                inner.push_back(resolved);
            }
            Err(error) => {
                warn!(reason = %error, "restore calibration queue lock poisoned while pushing result");
            }
        }
    }

    fn drain(&self) -> Vec<RestoreCalibrationResolved> {
        match self.inner.lock() {
            Ok(mut inner) => inner.drain(..).collect(),
            Err(error) => {
                warn!(reason = %error, "restore calibration queue lock poisoned while draining results");
                Vec::new()
            }
        }
    }
}

#[derive(Resource, Clone, Debug)]
pub(crate) struct DesktopEmitBridgeHealth {
    pub healthy: bool,
    pub last_failure_reason: Option<String>,
    pub last_failed_variant: Option<String>,
    pub failed_at: Option<Instant>,
}

impl Default for DesktopEmitBridgeHealth {
    fn default() -> Self {
        Self {
            healthy: true,
            last_failure_reason: None,
            last_failed_variant: None,
            failed_at: None,
        }
    }
}

#[derive(Resource, Clone, Debug, Default)]
pub(crate) struct DesktopEmitBridgeHealthShared {
    inner: Arc<Mutex<DesktopEmitBridgeHealth>>,
}

impl DesktopEmitBridgeHealthShared {
    pub(crate) fn snapshot(&self) -> DesktopEmitBridgeHealth {
        self.inner
            .lock()
            .map(|health| health.clone())
            .unwrap_or_else(|_| DesktopEmitBridgeHealth {
                healthy: false,
                last_failure_reason: Some("desktop emit bridge health lock poisoned".to_string()),
                last_failed_variant: None,
                failed_at: Some(Instant::now()),
            })
    }

    fn mark_unhealthy(&self, reason: impl Into<String>, variant: Option<&'static str>) {
        let reason = reason.into();
        match self.inner.lock() {
            Ok(mut health) => {
                health.healthy = false;
                health.last_failure_reason = Some(reason);
                health.last_failed_variant = variant.map(str::to_string);
                health.failed_at = Some(Instant::now());
            }
            Err(error) => {
                error!(reason = %error, "desktop emit bridge health lock poisoned while recording failure");
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DesktopWakeContextSnapshot {
    pub initialized: bool,
    pub stable_empty_session: bool,
    pub authority_trusted: bool,
    pub effective_zone_id: Option<String>,
    pub current_music_id: Option<MusicId>,
    pub current_cover_hash: Option<String>,
    pub current_cover_url_present: bool,
    /// Metadata completeness from raw PlayerState/projection fields, not from
    /// fallback-rendered desktop media snapshots.
    pub current_metadata_complete: bool,
    pub runtime_context_available: bool,
    pub startup_hidden: bool,
    pub from_autostart: bool,
    pub window_power_state: Option<DesktopWindowPowerState>,
    pub gui_lifecycle_state: Option<GuiLifecycleState>,
    pub wake_callback_registered: bool,
    pub fatal_asset_short_circuit: bool,
    pub desktop_media_runtime_ready: bool,
    pub desktop_media_runtime_pending: bool,
    pub desktop_media_disabled: bool,
}

impl DesktopWakeContextSnapshot {
    pub(crate) fn startup_boundary(
        startup_hidden: bool,
        from_autostart: bool,
        gui_lifecycle_state: GuiLifecycleState,
    ) -> Self {
        Self {
            initialized: false,
            runtime_context_available: !matches!(
                gui_lifecycle_state,
                GuiLifecycleState::SetupHost | GuiLifecycleState::BlockingErrorHost
            ),
            startup_hidden,
            from_autostart,
            gui_lifecycle_state: Some(gui_lifecycle_state),
            ..Default::default()
        }
    }

    pub(crate) fn fatal_asset_short_circuit(
        startup_hidden: bool,
        from_autostart: bool,
        gui_lifecycle_state: GuiLifecycleState,
    ) -> Self {
        Self {
            initialized: true,
            fatal_asset_short_circuit: true,
            runtime_context_available: true,
            startup_hidden,
            from_autostart,
            gui_lifecycle_state: Some(gui_lifecycle_state),
            ..Default::default()
        }
    }
}

#[derive(Debug, Default)]
struct DesktopWakeContextInner {
    snapshot: DesktopWakeContextSnapshot,
    context_bootstrap_requested: bool,
}

#[derive(Resource, Clone, Debug, Default)]
pub(crate) struct DesktopWakeContextStore {
    inner: Arc<Mutex<DesktopWakeContextInner>>,
}

#[derive(Clone, Debug)]
pub(crate) struct DesktopWakeContextReader {
    inner: Arc<Mutex<DesktopWakeContextInner>>,
}

impl DesktopWakeContextStore {
    pub(crate) fn reader(&self) -> DesktopWakeContextReader {
        DesktopWakeContextReader {
            inner: self.inner.clone(),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn update_snapshot(&self, snapshot: DesktopWakeContextSnapshot) {
        match self.inner.lock() {
            Ok(mut inner) => {
                if snapshot.initialized {
                    inner.context_bootstrap_requested = false;
                }
                inner.snapshot = snapshot;
            }
            Err(error) => {
                warn!(reason = %error, "desktop wake context lock poisoned while updating snapshot");
            }
        }
    }
}

impl DesktopWakeContextReader {
    pub(crate) fn snapshot(&self) -> DesktopWakeContextSnapshot {
        self.inner
            .lock()
            .map(|inner| inner.snapshot.clone())
            .unwrap_or_default()
    }

    fn request_context_bootstrap_once(&self) -> bool {
        match self.inner.lock() {
            Ok(mut inner) => {
                if inner.context_bootstrap_requested {
                    false
                } else {
                    inner.context_bootstrap_requested = true;
                    true
                }
            }
            Err(error) => {
                warn!(reason = %error, "desktop wake context lock poisoned while latching bootstrap");
                false
            }
        }
    }
}

pub(crate) struct DesktopEmitBridge {
    original_rx: UnboundedReceiver<Emt>,
    bridge_tx: UnboundedSender<Emt>,
    wake_handle: DesktopWakeBusHandle,
    context_reader: DesktopWakeContextReader,
    health: DesktopEmitBridgeHealthShared,
}

impl DesktopEmitBridge {
    pub(crate) fn new(
        original_rx: UnboundedReceiver<Emt>,
        bridge_tx: UnboundedSender<Emt>,
        wake_handle: DesktopWakeBusHandle,
        context_reader: DesktopWakeContextReader,
        health: DesktopEmitBridgeHealthShared,
    ) -> Self {
        Self {
            original_rx,
            bridge_tx,
            wake_handle,
            context_reader,
            health,
        }
    }

    pub(crate) async fn run(mut self) {
        loop {
            let emt = tokio::select! {
                // Settle a queued message before receiver closure so its send
                // failure (or normal ShuttingDown) is reported deterministically.
                biased;
                next = self.original_rx.recv() => {
                    let Some(emt) = next else { break; };
                    emt
                },
                _ = self.bridge_tx.closed() => return,
            };
            let variant = emt.variant_name();
            let app_is_shutting_down = matches!(&emt, Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown));
            let wake_source = classify_desktop_emit_wake(&emt, &self.context_reader);
            if self.bridge_tx.send(emt).is_err() {
                if app_is_shutting_down {
                    info!(
                        last_failed_variant = variant,
                        reason = "desktop emit bridge channel closed after ShuttingDown",
                        "desktop emit bridge stopped during app shutdown"
                    );
                } else {
                    self.health
                        .mark_unhealthy("desktop emit bridge channel closed", Some(variant));
                    error!(
                        last_failed_variant = variant,
                        reason = "desktop emit bridge channel closed",
                        "desktop emit bridge stopped after Bevy receiver closed"
                    );
                }
                return;
            }
            if let Some(source) = wake_source {
                self.wake_handle.request_wake(source);
            }
        }
        debug!("desktop emit bridge stopped after backend sender closed");
    }
}

pub(crate) fn spawn_desktop_emit_bridge(
    rt: &tokio::runtime::Handle,
    original_rx: UnboundedReceiver<Emt>,
    wake_handle: DesktopWakeBusHandle,
    context_reader: DesktopWakeContextReader,
    health: DesktopEmitBridgeHealthShared,
) -> UnboundedReceiver<Emt> {
    let (bridge_tx, bridge_rx) = unbounded_channel();
    let bridge = DesktopEmitBridge::new(original_rx, bridge_tx, wake_handle, context_reader, health.clone());
    let join = rt.spawn(bridge.run());
    rt.spawn(async move {
        if let Err(error) = join.await {
            health.mark_unhealthy(format!("desktop emit bridge task join failed: {error}"), None);
            error!(reason = %error, "desktop emit bridge task join failed");
        }
    });
    bridge_rx
}

fn classify_desktop_emit_wake(emt: &Emt, context_reader: &DesktopWakeContextReader) -> Option<DesktopWakeSource> {
    let context = context_reader.snapshot();
    match emt {
        Emt::PlayerStateChanged(state) => {
            if !context.initialized
                || !context.authority_trusted
                || context.effective_zone_id.as_deref() == Some(state.zone_id.as_str())
            {
                Some(DesktopWakeSource::EmitPlayerStateChanged)
            } else {
                None
            }
        }
        Emt::ControlAuthorityChanged(_) => Some(DesktopWakeSource::EmitControlAuthorityChanged),
        Emt::MusicMetadataUpdated(metas) => {
            if context
                .current_music_id
                .as_ref()
                .is_some_and(|current| metas.affects(current))
            {
                Some(DesktopWakeSource::EmitCurrentMetadataUpdated)
            } else {
                unknown_context_bootstrap_source(&context, context_reader)
            }
        }
        Emt::RemoteCoversDownloaded(msg) => {
            if !context.current_cover_url_present
                && context
                    .current_cover_hash
                    .as_deref()
                    .is_some_and(|current| msg.cover_hashes.iter().any(|hash| hash == current))
            {
                Some(DesktopWakeSource::EmitCurrentCoverDownloaded)
            } else {
                unknown_context_bootstrap_source(&context, context_reader)
            }
        }
        Emt::AppLifecycleChanged(AppLifecycle::Activated) => Some(DesktopWakeSource::EmitAppLifecycleActivated),
        Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown) => Some(DesktopWakeSource::EmitAppLifecycleShuttingDown),
        Emt::AppLifecycleChanged(AppLifecycle::SetupHost) => None,
        Emt::BlockingStartupError(_) => {
            if context.startup_hidden || !context.runtime_context_available {
                Some(DesktopWakeSource::EmitBlockingStartupError)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn unknown_context_bootstrap_source(
    context: &DesktopWakeContextSnapshot,
    context_reader: &DesktopWakeContextReader,
) -> Option<DesktopWakeSource> {
    if metadata_cover_context_bootstrap_allowed(context) && context_reader.request_context_bootstrap_once() {
        Some(DesktopWakeSource::EmitContextBootstrap)
    } else {
        None
    }
}

fn metadata_cover_context_bootstrap_allowed(context: &DesktopWakeContextSnapshot) -> bool {
    !context.initialized
        && !context.stable_empty_session
        && !context.desktop_media_disabled
        && !context.fatal_asset_short_circuit
        && !matches!(
            context.gui_lifecycle_state,
            Some(GuiLifecycleState::SetupHost | GuiLifecycleState::BlockingErrorHost)
        )
}

pub(crate) fn install_desktop_wake_systems(app: &mut App) {
    app.init_resource::<DesktopWakeDrainState>()
        .init_resource::<RestoreCalibrationQueue>()
        .init_resource::<DesktopEmitBridgeHealth>()
        .configure_sets(
            Update,
            (
                DesktopWakeSet::BeginDrain.before(PlaybackDisplayClockSet::Ingest),
                DesktopWakeSet::RestoreCalibrationApply
                    .after(PlaybackDisplayClockSet::Ingest)
                    .before(PlaybackDisplayClockSet::Refresh),
                DesktopWakeSet::CompleteDrain.after(PlaybackDisplayClockSet::Consumers),
            ),
        )
        .add_systems(Update, begin_update_drain_system.in_set(DesktopWakeSet::BeginDrain))
        .add_systems(
            Update,
            drain_restore_calibration_queue_system.in_set(DesktopWakeSet::RestoreCalibrationApply),
        )
        .add_systems(
            Update,
            (sync_desktop_emit_bridge_health_system, complete_update_drain_system)
                .in_set(DesktopWakeSet::CompleteDrain),
        );
}

fn drain_restore_calibration_queue_system(world: &mut World) {
    let Some(queue) = world.get_resource::<RestoreCalibrationQueue>().cloned() else {
        return;
    };
    for resolved in queue.drain() {
        let hidden_duration_ms = resolved.hidden_duration.as_millis() as u64;
        let received_lag_ms = resolved.received_at.duration_since(resolved.requested_at).as_millis() as u64;
        let result = apply_stale_gated_realtime_player_state_to_world(
            world,
            &StaleGatedRealtimePlayerStateGate {
                generation: resolved.generation,
                started_zone_id: resolved.started_zone_id.clone(),
                started_authority_revision: resolved.started_authority_revision,
                baseline_realtime_version: resolved.baseline_realtime_version,
                requested_at: resolved.requested_at,
                ttl: RESTORE_CALIBRATION_TTL,
            },
            &resolved.state,
            Instant::now(),
        );
        tracing::info!(
            recovery_stage = "restore_calibration",
            zone_id = %resolved.started_zone_id,
            hidden_duration_ms,
            request_result = ?result,
            generation = resolved.generation,
            authority_revision = resolved.started_authority_revision,
            baseline_realtime_version = ?resolved.baseline_realtime_version,
            received_lag_ms,
            "restore calibration result applied"
        );
    }
}

fn begin_update_drain_system(bus: Option<Res<DesktopWakeBus>>, mut drain_state: ResMut<DesktopWakeDrainState>) {
    drain_state.current = bus.map(|bus| bus.begin_update_drain());
}

fn complete_update_drain_system(bus: Option<Res<DesktopWakeBus>>, mut drain_state: ResMut<DesktopWakeDrainState>) {
    let (Some(bus), Some(drain)) = (bus, drain_state.current.take()) else {
        return;
    };
    bus.complete_update_drain(drain);
}

fn sync_desktop_emit_bridge_health_system(
    shared: Option<Res<DesktopEmitBridgeHealthShared>>,
    mut health: ResMut<DesktopEmitBridgeHealth>,
) {
    let Some(shared) = shared else {
        return;
    };
    *health = shared.snapshot();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use lianyin_share::frontend_wake::FrontendWakeHandle;
    use lianyin_share::structs::{
        emit::{Emt, RemoteCoversDownloadedMsg},
        lifecycle::{AppLifecycle, NetworkStatus},
        music::MusicMeta,
        player_state::PlayerState,
    };
    use tokio::sync::mpsc;

    #[derive(Resource, Default)]
    struct ScheduleOrder(Vec<&'static str>);

    fn record_ingest_order(mut order: ResMut<ScheduleOrder>) {
        order.0.push("ingest");
    }

    fn record_restore_calibration_order(mut order: ResMut<ScheduleOrder>) {
        order.0.push("restore_calibration");
    }

    fn record_refresh_order(mut order: ResMut<ScheduleOrder>) {
        order.0.push("refresh");
    }

    fn record_consumers_order(mut order: ResMut<ScheduleOrder>) {
        order.0.push("consumers");
    }

    fn counting_bus() -> (DesktopWakeBus, Arc<AtomicUsize>) {
        let frontend_wake = FrontendWakeHandle::default();
        let bus = DesktopWakeBus::new(frontend_wake);
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        bus.register_callback(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        (bus, calls)
    }

    fn music_meta(id: MusicId) -> MusicMeta {
        MusicMeta {
            id,
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn desktop_wake_callback_registration_flushes_pending_request() {
        let frontend_wake = FrontendWakeHandle::default();
        let bus = DesktopWakeBus::new(frontend_wake);

        bus.handle().request_wake(DesktopWakeSource::EmitPlayerStateChanged);
        assert_eq!(bus.snapshot().requested_generation, 1);
        assert_eq!(bus.snapshot().delivered_generation, 0);

        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        bus.register_callback(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let snapshot = bus.snapshot();
        assert_eq!(snapshot.requested_generation, 1);
        assert_eq!(snapshot.delivered_generation, 1);
        assert!(snapshot.in_flight);
        assert_eq!(
            snapshot.last_sources,
            vec![
                DesktopWakeSource::EmitPlayerStateChanged,
                DesktopWakeSource::CallbackRegisteredFlush,
            ]
        );
    }

    #[test]
    fn desktop_wake_requests_coalesce_while_in_flight() {
        let (bus, calls) = counting_bus();
        let handle = bus.handle();

        handle.request_wake(DesktopWakeSource::EmitPlayerStateChanged);
        handle.request_wake(DesktopWakeSource::EmitControlAuthorityChanged);
        handle.request_wake(DesktopWakeSource::EmitAppLifecycleActivated);

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let snapshot = bus.snapshot();
        assert_eq!(snapshot.requested_generation, 3);
        assert_eq!(snapshot.delivered_generation, 1);
        assert!(snapshot.in_flight);
    }

    #[test]
    fn desktop_wake_request_during_drain_is_sent_after_complete() {
        let (bus, calls) = counting_bus();
        let handle = bus.handle();

        handle.request_wake(DesktopWakeSource::EmitPlayerStateChanged);
        let drain = bus.begin_update_drain();
        handle.request_wake(DesktopWakeSource::EmitCurrentMetadataUpdated);
        bus.complete_update_drain(drain);

        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let snapshot = bus.snapshot();
        assert_eq!(snapshot.drained_generation, 1);
        assert_eq!(snapshot.delivered_generation, 2);
        assert!(snapshot.in_flight);
    }

    #[test]
    fn desktop_wake_failed_send_remains_retryable() {
        let frontend_wake = FrontendWakeHandle::default();
        let bus = DesktopWakeBus::new(frontend_wake);
        bus.register_callback(|| Err("event loop closed".to_string()));

        bus.handle().request_wake(DesktopWakeSource::EmitBlockingStartupError);
        let failed = bus.snapshot();
        assert_eq!(failed.requested_generation, 1);
        assert_eq!(failed.delivered_generation, 0);
        assert!(!failed.in_flight);

        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        bus.register_callback(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(bus.snapshot().in_flight);
    }

    #[test]
    fn desktop_wake_failure_retries_request_added_during_callback() {
        let frontend_wake = FrontendWakeHandle::default();
        let bus = DesktopWakeBus::new(frontend_wake);
        let handle = bus.handle();
        let retry_handle = handle.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        bus.register_callback(move || {
            if observed.fetch_add(1, Ordering::SeqCst) == 0 {
                retry_handle.request_wake(DesktopWakeSource::EmitControlAuthorityChanged);
                Err("event loop closed once".to_string())
            } else {
                Ok(())
            }
        });

        handle.request_wake(DesktopWakeSource::EmitPlayerStateChanged);

        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let snapshot = bus.snapshot();
        assert_eq!(snapshot.requested_generation, 2);
        assert_eq!(snapshot.delivered_generation, 2);
        assert!(snapshot.in_flight);
    }

    #[test]
    fn restore_calibration_apply_set_runs_after_ingest_before_refresh_and_consumers() {
        let mut app = App::new();
        app.configure_sets(
            Update,
            (
                PlaybackDisplayClockSet::Ingest,
                PlaybackDisplayClockSet::Refresh,
                PlaybackDisplayClockSet::Consumers,
            )
                .chain(),
        );
        install_desktop_wake_systems(&mut app);
        app.init_resource::<ScheduleOrder>().add_systems(
            Update,
            (
                record_ingest_order.in_set(PlaybackDisplayClockSet::Ingest),
                record_restore_calibration_order.in_set(DesktopWakeSet::RestoreCalibrationApply),
                record_refresh_order.in_set(PlaybackDisplayClockSet::Refresh),
                record_consumers_order.in_set(PlaybackDisplayClockSet::Consumers),
            ),
        );

        app.update();

        assert_eq!(
            app.world().resource::<ScheduleOrder>().0,
            vec!["ingest", "restore_calibration", "refresh", "consumers"]
        );
    }

    #[tokio::test]
    async fn desktop_emit_bridge_send_failure_updates_health_and_stops() {
        let (raw_tx, raw_rx) = mpsc::unbounded_channel();
        let (bridge_tx, bridge_rx) = mpsc::unbounded_channel::<Emt>();
        drop(bridge_rx);

        let (bus, calls) = counting_bus();
        let health = DesktopEmitBridgeHealthShared::default();
        let context = DesktopWakeContextStore::default();
        let bridge = DesktopEmitBridge::new(raw_rx, bridge_tx, bus.handle(), context.reader(), health.clone());

        raw_tx
            .send(Emt::NetworkStatusChanged(NetworkStatus::Disabled))
            .expect("raw bridge input should accept first message");
        drop(raw_tx);

        bridge.run().await;

        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let snapshot = health.snapshot();
        assert!(!snapshot.healthy);
        assert_eq!(snapshot.last_failed_variant.as_deref(), Some("NetworkStatusChanged"));
        assert!(
            snapshot
                .last_failure_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("closed"))
        );
        assert!(snapshot.failed_at.is_some());
    }

    #[tokio::test]
    async fn desktop_emit_bridge_shutting_down_does_not_mark_receiver_close_unhealthy() {
        let (raw_tx, raw_rx) = mpsc::unbounded_channel();
        let (bridge_tx, bridge_rx) = mpsc::unbounded_channel::<Emt>();
        drop(bridge_rx);

        let (bus, calls) = counting_bus();
        let health = DesktopEmitBridgeHealthShared::default();
        let context = DesktopWakeContextStore::default();
        let bridge = DesktopEmitBridge::new(raw_rx, bridge_tx, bus.handle(), context.reader(), health.clone());

        raw_tx
            .send(Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown))
            .expect("raw bridge input should accept shutdown message");
        drop(raw_tx);

        bridge.run().await;

        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(health.snapshot().healthy);
        assert!(health.snapshot().last_failure_reason.is_none());
    }

    #[tokio::test]
    async fn desktop_wake_emit_bridge_preserves_message_order() {
        let (raw_tx, raw_rx) = mpsc::unbounded_channel();
        let (bridge_tx, mut bridge_rx) = mpsc::unbounded_channel();
        let (bus, _) = counting_bus();
        let health = DesktopEmitBridgeHealthShared::default();
        let context = DesktopWakeContextStore::default();
        let bridge = DesktopEmitBridge::new(raw_rx, bridge_tx, bus.handle(), context.reader(), health);

        raw_tx
            .send(Emt::NetworkStatusChanged(NetworkStatus::Disabled))
            .expect("raw bridge input should accept first message");
        raw_tx
            .send(Emt::AppLifecycleChanged(AppLifecycle::Activated))
            .expect("raw bridge input should accept second message");
        drop(raw_tx);

        bridge.run().await;

        let first = bridge_rx.try_recv().expect("bridge should forward first message");
        let second = bridge_rx.try_recv().expect("bridge should forward second message");
        assert_eq!(first.variant_name(), "NetworkStatusChanged");
        assert_eq!(second.variant_name(), "AppLifecycleChanged");
    }

    #[tokio::test]
    async fn desktop_emit_bridge_requests_wake_after_forwarding_message() {
        let (raw_tx, raw_rx) = mpsc::unbounded_channel();
        let (bridge_tx, bridge_rx) = mpsc::unbounded_channel::<Emt>();
        let frontend_wake = FrontendWakeHandle::default();
        let bus = DesktopWakeBus::new(frontend_wake);
        let observed = Arc::new(Mutex::new((bridge_rx, Vec::<&'static str>::new())));
        let observed_callback = observed.clone();
        bus.register_callback(move || {
            let mut observed = observed_callback.lock().map_err(|error| error.to_string())?;
            if let Ok(emt) = observed.0.try_recv() {
                observed.1.push(emt.variant_name());
            }
            Ok(())
        });
        let health = DesktopEmitBridgeHealthShared::default();
        let context = DesktopWakeContextStore::default();
        let bridge = DesktopEmitBridge::new(raw_rx, bridge_tx, bus.handle(), context.reader(), health);

        raw_tx
            .send(Emt::PlayerStateChanged(PlayerState {
                zone_id: "zone-a".to_string(),
                ..Default::default()
            }))
            .expect("raw bridge input should accept first message");
        drop(raw_tx);

        bridge.run().await;

        let observed = observed.lock().expect("observed bridge receiver should be readable");
        assert_eq!(observed.1, vec!["PlayerStateChanged"]);
    }

    #[test]
    fn desktop_wake_classifier_wakes_for_current_cover_download() {
        let context = DesktopWakeContextStore::default();
        context.update_snapshot(DesktopWakeContextSnapshot {
            initialized: true,
            current_cover_hash: Some("cover-a".to_string()),
            current_cover_url_present: false,
            ..Default::default()
        });
        let emt = Emt::RemoteCoversDownloaded(RemoteCoversDownloadedMsg {
            cover_hashes: vec!["cover-a".to_string()],
            ..Default::default()
        });

        let source = classify_desktop_emit_wake(&emt, &context.reader());

        assert_eq!(source, Some(DesktopWakeSource::EmitCurrentCoverDownloaded));
    }

    #[test]
    fn desktop_wake_classifier_wakes_for_current_metadata_and_current_player_state_only() {
        let current_music_id = MusicId::from(uuid::Uuid::from_u128(1));
        let other_music_id = MusicId::from(uuid::Uuid::from_u128(2));
        let context = DesktopWakeContextStore::default();
        context.update_snapshot(DesktopWakeContextSnapshot {
            initialized: true,
            authority_trusted: true,
            effective_zone_id: Some("zone-a".to_string()),
            current_music_id: Some(current_music_id.clone()),
            ..Default::default()
        });
        let reader = context.reader();

        assert_eq!(
            classify_desktop_emit_wake(
                &Emt::MusicMetadataUpdated(vec![music_meta(current_music_id)].into()),
                &reader
            ),
            Some(DesktopWakeSource::EmitCurrentMetadataUpdated)
        );
        assert_eq!(
            classify_desktop_emit_wake(
                &Emt::MusicMetadataUpdated(vec![music_meta(other_music_id)].into()),
                &reader
            ),
            None
        );
        assert_eq!(
            classify_desktop_emit_wake(
                &Emt::PlayerStateChanged(PlayerState {
                    zone_id: "zone-a".to_string(),
                    ..Default::default()
                }),
                &reader
            ),
            Some(DesktopWakeSource::EmitPlayerStateChanged)
        );
        assert_eq!(
            classify_desktop_emit_wake(
                &Emt::PlayerStateChanged(PlayerState {
                    zone_id: "zone-b".to_string(),
                    ..Default::default()
                }),
                &reader
            ),
            None
        );
    }

    #[test]
    fn desktop_wake_classifier_latches_unknown_context_bootstrap_once() {
        let context = DesktopWakeContextStore::default();
        let reader = context.reader();
        let emt = Emt::RemoteCoversDownloaded(RemoteCoversDownloadedMsg {
            cover_hashes: vec!["cover-a".to_string()],
            ..Default::default()
        });

        assert_eq!(
            classify_desktop_emit_wake(&emt, &reader),
            Some(DesktopWakeSource::EmitContextBootstrap)
        );
        assert_eq!(classify_desktop_emit_wake(&emt, &reader), None);
    }

    #[test]
    fn desktop_wake_context_bootstrap_latch_clears_after_initialized_snapshot() {
        let context = DesktopWakeContextStore::default();
        let reader = context.reader();
        let emt = Emt::RemoteCoversDownloaded(RemoteCoversDownloadedMsg {
            cover_hashes: vec!["cover-a".to_string()],
            ..Default::default()
        });

        assert_eq!(
            classify_desktop_emit_wake(&emt, &reader),
            Some(DesktopWakeSource::EmitContextBootstrap)
        );
        assert_eq!(classify_desktop_emit_wake(&emt, &reader), None);

        context.update_snapshot(DesktopWakeContextSnapshot {
            initialized: true,
            ..Default::default()
        });
        context.update_snapshot(DesktopWakeContextSnapshot::default());

        assert_eq!(
            classify_desktop_emit_wake(&emt, &reader),
            Some(DesktopWakeSource::EmitContextBootstrap)
        );
    }

    #[test]
    fn desktop_wake_context_bootstrap_is_blocked_by_runtime_boundaries() {
        let emt = Emt::RemoteCoversDownloaded(RemoteCoversDownloadedMsg {
            cover_hashes: vec!["cover-a".to_string()],
            ..Default::default()
        });
        for context_snapshot in [
            DesktopWakeContextSnapshot {
                desktop_media_disabled: true,
                ..Default::default()
            },
            DesktopWakeContextSnapshot {
                fatal_asset_short_circuit: true,
                ..Default::default()
            },
            DesktopWakeContextSnapshot {
                gui_lifecycle_state: Some(GuiLifecycleState::SetupHost),
                ..Default::default()
            },
            DesktopWakeContextSnapshot {
                gui_lifecycle_state: Some(GuiLifecycleState::BlockingErrorHost),
                ..Default::default()
            },
            DesktopWakeContextSnapshot {
                stable_empty_session: true,
                ..Default::default()
            },
        ] {
            let context = DesktopWakeContextStore::default();
            context.update_snapshot(context_snapshot);

            assert_eq!(classify_desktop_emit_wake(&emt, &context.reader()), None);
        }
    }

    #[test]
    fn desktop_wake_startup_setup_host_snapshot_blocks_context_bootstrap_before_first_refresh() {
        let context = DesktopWakeContextStore::default();
        context.update_snapshot(DesktopWakeContextSnapshot::startup_boundary(
            false,
            false,
            GuiLifecycleState::SetupHost,
        ));
        let emt = Emt::RemoteCoversDownloaded(RemoteCoversDownloadedMsg {
            cover_hashes: vec!["cover-a".to_string()],
            ..Default::default()
        });

        assert_eq!(classify_desktop_emit_wake(&emt, &context.reader()), None);
    }
}
