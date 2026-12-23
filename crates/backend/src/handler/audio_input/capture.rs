use super::super::{Handler, playback::ZoneControlNotReady};
use crate::music_player::{
    audio_input::capture::{CaptureAction, NativeCaptureError},
    types::{SavedInputLabel, ZoneInputSource},
};
use anyhow::{Context, Result};
use lianyin_share::structs::{
    audio_input::{
        AudioInputPurpose, AudioSource, AudioSourceLocation, LOCAL_CAPTURE_SOURCE_ID, LocalAudioCapture,
        LocalCaptureStatus,
    },
    emit::EmitSenderTrait,
    zone_control::ZoneTarget,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Default)]
pub(in crate::handler) struct CaptureRoute {
    binding: Option<(String, Uuid)>,
    issue: Option<LocalCaptureStatus>,
    pending: watch::Sender<Option<PendingCapture>>,
}

#[derive(Clone, PartialEq, Eq)]
struct PendingCapture {
    source: AudioSource,
    sequence: u64,
    waiting_for: LocalCaptureStatus,
}

impl Handler {
    pub async fn get_local_audio_capture(&self) -> Result<LocalAudioCapture> {
        let route = self.local_capture_route.lock().await;
        let source = self
            .db
            .list_audio_sources()?
            .into_iter()
            .find(|s| s.id == LOCAL_CAPTURE_SOURCE_ID);
        let status = if !source.as_ref().is_some_and(|s| s.location.is_enabled()) {
            LocalCaptureStatus::Off
        } else if let Some(issue) = route.issue {
            issue
        } else if self
            .music_player_controller
            .local_capture(CaptureAction::Read)
            .await?
            .is_some()
        {
            LocalCaptureStatus::Ready
        } else {
            LocalCaptureStatus::Unavailable
        };
        Ok(LocalAudioCapture { source, status })
    }

    pub(super) async fn release_capture_binding(&self, route: &mut CaptureRoute) {
        route.pending.send_replace(None);
        if let Some((zone, request)) = route.binding.take() {
            let _ = self.music_player_controller.stop_audio_input(zone, request).await;
        }
        route.issue = None;
    }

    pub(super) async fn apply_capture(
        &self,
        source: &AudioSource,
        route: &mut CaptureRoute,
        sequence: u64,
    ) -> Result<()> {
        let enabled = matches!(source.location, AudioSourceLocation::LocalCapture { enabled: true });
        let target = source.default_zone_id.as_ref().filter(|_| enabled);
        let existing = self.music_player_controller.local_capture(CaptureAction::Read).await?;
        if existing.is_none() || route.binding.as_ref().is_some_and(|(zone, _)| Some(zone) != target) {
            self.release_capture_binding(route).await;
        } else {
            route.pending.send_replace(None);
            route.issue = None;
        }
        if !enabled {
            self.music_player_controller
                .local_capture(CaptureAction::Disable)
                .await?;
            return Ok(());
        }
        let defer = |route: &mut CaptureRoute, waiting_for| {
            route.issue = Some(waiting_for);
            route.pending.send_replace(Some(PendingCapture {
                source: source.clone(),
                sequence,
                waiting_for,
            }));
        };
        let live = match existing {
            Some(live) => live,
            None => self
                .music_player_controller
                .local_capture(CaptureAction::Enable)
                .await
                .inspect_err(|error| {
                    let issue = error
                        .downcast_ref::<NativeCaptureError>()
                        .map_or(LocalCaptureStatus::Unavailable, NativeCaptureError::status);
                    if matches!(
                        issue,
                        LocalCaptureStatus::NeedsAudioSession | LocalCaptureStatus::NeedsVirtualOutput
                    ) {
                        defer(route, issue);
                    } else {
                        route.issue = Some(issue);
                    }
                })?
                .context("Audio capture did not start.")?,
        };
        if let Some(zone) = target
            && route.binding.is_none()
        {
            let grant = match self.audio_input_grant(zone).await {
                Ok(grant) => grant,
                Err(error) if error.is::<ZoneControlNotReady>() => {
                    defer(route, LocalCaptureStatus::WaitingForZone);
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            let request = self
                .music_player_controller
                .with_request_sequence(sequence)
                .submit_audio_location(
                    zone.clone(),
                    ZoneInputSource::Live(live),
                    AudioInputPurpose::Background,
                    Some(SavedInputLabel {
                        id: source.id,
                        name: source.name.clone(),
                        endpoint_id: None,
                    }),
                    grant,
                )
                .await?;
            route.binding = Some((zone.clone(), request.id));
        }
        Ok(())
    }

    /// An enabled input can outlive its chosen speaker. Keep only the current routing intent.
    pub(crate) async fn run_local_audio_capture(&self, initial_sequence: u64, shutdown: CancellationToken) {
        let (mut events, restored) = {
            let mut route = self.local_capture_route.lock().await;
            let events = route.pending.subscribe();
            let restored = self.restore_capture(&mut route, initial_sequence).await;
            (events, restored)
        };
        if let Err(error) = &restored {
            tracing::debug!(%error, "saved capture could not start");
        }
        if !matches!(restored, Ok(false)) {
            self.emit_sender.audio_sources_changed(()).await;
        }
        loop {
            let request = events.borrow_and_update().clone();
            let Some(request) = request else {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = events.changed() => continue,
                }
            };
            let ready = tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = events.changed() => continue,
                ready = self.wait_for_capture_target(&request) => ready,
            };
            let mut route = self.local_capture_route.lock().await;
            if route.pending.borrow().as_ref() != Some(&request) {
                continue;
            }
            let previous = route.issue;
            if matches!(ready, Ok(true)) {
                if let Err(error) = self.apply_capture(&request.source, &mut route, request.sequence).await {
                    tracing::debug!(%error, "capture route could not start");
                }
            } else {
                route.pending.send_replace(None);
                if matches!(ready, Ok(false)) {
                    route.issue = None; // A newer playback choice owns this Zone.
                }
            }
            let changed = previous != route.issue;
            drop(route);
            if changed {
                self.emit_sender.audio_sources_changed(()).await;
            }
        }
    }

    async fn restore_capture(&self, route: &mut CaptureRoute, sequence: u64) -> Result<bool> {
        if route.binding.is_some() || route.issue.is_some() {
            return Ok(false);
        }
        let Some(source) = self.db.list_audio_sources()?.into_iter().find(|s| {
            s.id == LOCAL_CAPTURE_SOURCE_ID && matches!(s.location, AudioSourceLocation::LocalCapture { enabled: true })
        }) else {
            return Ok(false);
        };
        self.apply_capture(&source, route, sequence).await?;
        Ok(true)
    }

    async fn wait_for_capture_target(&self, request: &PendingCapture) -> Result<bool> {
        if request.waiting_for != LocalCaptureStatus::WaitingForZone {
            // Retry when the audio session or virtual output becomes available.
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            return Ok(true);
        }
        let zone = request
            .source
            .default_zone_id
            .as_ref()
            .context("Choose a playback zone.")?;
        let target = ZoneTarget {
            zone_id: zone.clone(),
            host_endpoint_id: self.local_endpoint_id().parse()?,
        };
        let mut updates = self
            .music_player_controller
            .observe_zone_shared_state(target, None, None, Vec::new())
            .await?;
        loop {
            let input = updates
                .borrow_and_update()
                .as_ref()
                .map(|s| s.input_id)
                .map_err(|e| *e)?;
            if input > request.sequence {
                return Ok(false);
            }
            match self.audio_input_grant(zone).await {
                Ok(_) => return Ok(true),
                Err(error) if error.is::<ZoneControlNotReady>() => updates.changed().await?,
                Err(error) => return Err(error),
            }
        }
    }
}
