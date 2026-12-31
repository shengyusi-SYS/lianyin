//! Independent input bindings and request results owned by the existing Zone.

use std::collections::VecDeque;

#[path = "file_overlay.rs"]
mod file_overlay;

use lianyin_share::structs::audio_input::{
    AudioInputRequest, AudioInputRequestStatus, AudioInputResult, ZoneMixingSettings,
};
use lianyin_share::structs::player_state::{PlaybackPosition, PlayerState, PrecisePlaybackProgress};
use lianyin_share::structs::{
    audio_format::ChannelLayout,
    player_state::LiveProgram,
    sync_types::SyncSampleFormat,
    transport_profile::{TransportProfile, TransportProfileMetadata},
};
use uuid::Uuid;

use crate::music_player::{
    audio_input::live::LiveInput,
    quality::{self, LiveFact, source_buffer::SourceBufferIdentity},
    types::{LoadSource, PreciseOperationGrant, TrackInfo, ZoneInputSource},
};

#[derive(Clone)]
pub(super) enum InputRestart {
    File(LoadSource),
    #[cfg(not(feature = "local-preview"))]
    SharedFile(crate::music_player::audio_input::shared::SharedFile),
    Live(Arc<LiveInput>),
}

impl InputRestart {
    fn live_program(&self) -> Option<tokio::sync::watch::Receiver<Option<LiveProgram>>> {
        match self {
            Self::Live(input) => input.program(),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(super) struct InputBinding {
    pub(super) id: Uuid,
    pub(super) restart: InputRestart,
    pub(super) track_info: TrackInfo,
    /// Position confirmed by output presentation, not producer read-ahead.
    pub(super) position_ms: u64,
}

#[derive(Default)]
pub(super) enum BackgroundBinding {
    #[default]
    Queue,
    Empty,
    Input(InputBinding),
}

/// A standalone overlay has its own running output clock. The selected
/// background keeps its transport state and doesn't advance on that clock.
#[derive(Clone, Copy)]
struct QuietBackground {
    state: PlaybackState,
    position_ms: u64,
}

struct InputTrack {
    program: LiveProgram,
    album: Option<String>,
    duration_ms: Option<u64>,
    // The sender's position and the input's presentation clock at that instant.
    anchor: Option<(u64, u64)>,
    cover: Option<(String, tempfile::TempPath)>,
}

type Member = (lianyin_share::EndpointId, Uuid);
#[cfg(not(feature = "local-preview"))]
mod private;

struct AudioInputEntry {
    owner: Option<Member>,
    writer: Option<crate::local_audio_stream::Writer>,
    track: Option<InputTrack>,
    request: AudioInputRequest,
    execution: Option<Uuid>,
    observation: Option<Arc<LiveFact>>,
}

#[derive(Clone, Copy)]
pub(super) struct ProducerFormat {
    pub(super) samples: SyncSampleFormat,
    pub(super) layout: Option<ChannelLayout>,
    pub(super) profile: TransportProfile,
}

#[derive(Default)]
pub(super) struct AudioInputs {
    requests: VecDeque<AudioInputEntry>,
    revision: u64,
    last_changed: Option<Uuid>,
    pub(super) queue_input: Option<Uuid>,
    pub(super) live_program: Option<tokio::sync::watch::Receiver<Option<LiveProgram>>>,
    pub(super) queue_position_ms: u64,
    /// Last wait state sent by the progress loop, never a playback intent.
    pub(super) reported_file_wait: bool,
    pub(super) retained_queue_position: Option<crate::music_player::types::PlaybackPosition>,

    // Independent initial reads. Only the output handoff is serialized.
    incoming: [Option<InputPreparation>; 2],
    pending: Option<InputPreparation>,
    pub(super) candidate: Option<PreparedInput>,
    committing: Option<(InputBinding, AudioInputPurpose)>,
    resume_reply: Option<AudioInputCompletion>,
    pub(super) format: Option<ProducerFormat>,
    pub(super) restoring_overlay: Option<(Uuid, tokio_util::sync::CancellationToken)>,
    pub(super) file_overlays: Option<crate::music_player::sync::file_overlay::FileOverlayBus>,
    pub(super) commands: Option<std::sync::mpsc::Sender<MixerCommand>>,
    pub(super) timeline: Option<Arc<std::sync::Mutex<crate::music_player::zone_audio::timeline::InputTimeline>>>,
    pub(super) producer_prefix: Option<super::broadcast_producer::BroadcastPrefixHandle>,
    pub(super) producer_id: Option<Uuid>,
    pub(super) background: BackgroundBinding,
    quiet_background: Option<QuietBackground>,
    pub(super) overlay: Option<InputBinding>,
    pub(super) settings: ZoneMixingSettings,
    pub(super) latency: crate::music_player::zone_audio::latency::ZoneOutputLatency,
}

impl AudioInputs {
    fn is_bound(&self, id: Uuid) -> bool {
        self.overlay.as_ref().is_some_and(|binding| binding.id == id)
            || matches!(&self.background, BackgroundBinding::Input(binding) if binding.id == id)
    }

    pub(super) fn shared_overlay(
        &self,
        viewer: Option<Member>,
    ) -> Option<lianyin_share::structs::zone_control::ZoneOverlay> {
        let id = self.overlay.as_ref()?.id;
        let entry = self
            .requests
            .iter()
            .find(|e| e.request.id == id && !matches!(e.request.status, AudioInputRequestStatus::Ended { .. }))?;
        Some(lianyin_share::structs::zone_control::ZoneOverlay {
            id,
            title: entry.request.title.clone(),
            can_stop: viewer.is_none() || entry.owner == viewer,
        })
    }
    pub(super) fn is_queue_background(&self) -> bool {
        matches!(self.background, BackgroundBinding::Queue)
    }

    fn track(&self) -> Option<&InputTrack> {
        let BackgroundBinding::Input(binding) = &self.background else {
            return None;
        };
        self.requests
            .iter()
            .find(|entry| entry.request.id == binding.id)?
            .track
            .as_ref()
    }

    pub(super) fn project_track_position(
        &self,
        position: &mut PlaybackPosition,
        progress: &mut Option<PrecisePlaybackProgress>,
    ) {
        let Some(track) = self.track() else { return };
        let Some((offset, start)) = track.anchor else {
            position.current_ms = 0;
            position.total_ms = 0;
            *progress = None;
            return;
        };
        position.total_ms = track.duration_ms.unwrap_or(0);
        position.current_ms = Zone::clamp_position(
            position.total_ms,
            offset.saturating_add(position.current_ms.saturating_sub(start)),
        );
    }

    pub(super) fn project_track(&self, state: &mut PlayerState) {
        if let Some(track) = self.track() {
            state.album = Some(track.album.clone().unwrap_or_default());
            state.cover_hash = Some(track.cover.as_ref().map(|(hash, _)| hash.clone()).unwrap_or_default());
        }
    }

    fn update_track(
        &mut self,
        id: Uuid,
        change: crate::music_player::types::InputTrackChange,
        now: u64,
    ) -> Option<AudioInputRequest> {
        use crate::music_player::types::InputTrackChange::*;
        let entry = self.requests.iter_mut().find(|entry| entry.request.id == id)?;
        if entry.request.purpose != AudioInputPurpose::Background
            || matches!(entry.request.status, AudioInputRequestStatus::Ended { .. })
        {
            return None;
        }
        match change {
            Start {
                title,
                artist,
                album,
                duration_ms,
                position_ms,
            } => {
                let track_id = Some(Uuid::now_v7());
                entry.track = Some(InputTrack {
                    program: LiveProgram {
                        track_id,
                        title,
                        artist,
                    },
                    album,
                    duration_ms,
                    anchor: position_ms.map(|offset| (offset, now)),
                    cover: None,
                });
            }
            Clear => entry.track = None,
            Position { track_id, position_ms } if entry.request.track_id == Some(track_id) => {
                entry.track.as_mut()?.anchor = Some((position_ms, now))
            }
            Cover { track_id, hash, file } if entry.request.track_id == Some(track_id) => {
                entry.track.as_mut()?.cover = Some((hash, file))
            }
            _ => return None,
        }
        entry.request.track_id = entry.track.as_ref().and_then(|track| track.program.track_id);
        Some(entry.request.clone())
    }

    pub(super) fn request(&self, id: Uuid) -> Option<AudioInputRequest> {
        self.requests
            .iter()
            .find(|entry| entry.request.id == id)
            .map(|entry| entry.request.clone())
    }

    pub(super) fn accept(&mut self, request: AudioInputRequest) {
        self.last_changed = Some(request.id);
        let observation = Some(quality::retain(quality::input_event(&request, None)));
        self.requests.push_back(AudioInputEntry {
            owner: None,
            writer: None,
            track: None,
            request,
            execution: None,
            observation,
        });
    }

    fn started(&mut self, id: Uuid, execution: Option<Uuid>) -> bool {
        let Some(entry) = self.requests.iter_mut().find(|entry| entry.request.id == id) else {
            return false;
        };
        let preparing = match entry.request.status {
            AudioInputRequestStatus::Preparing => true,
            AudioInputRequestStatus::Running => false,
            AudioInputRequestStatus::Ended { .. } => return false,
        };
        if preparing {
            entry.request.status = AudioInputRequestStatus::Running;
            self.last_changed = Some(id);
        }
        if preparing || entry.execution != execution {
            entry.execution = execution;
            entry.observation = Some(quality::retain(quality::input_event(&entry.request, execution)));
        }
        preparing
    }

    /// Input completion leaves the output's already submitted tail untouched.
    pub(super) fn finish(&mut self, id: Uuid, result: AudioInputResult) {
        if let Some(entry) = self.requests.iter_mut().find(|entry| entry.request.id == id)
            && !matches!(entry.request.status, AudioInputRequestStatus::Ended { .. })
        {
            entry.request.status = AudioInputRequestStatus::Ended { result };
            entry.track = None;
            entry.request.track_id = None;
            entry.writer = None;
            entry.observation = None;
            quality::record(quality::input_event(&entry.request, entry.execution), true);
            self.last_changed = Some(id);
        }
        // Keep a small query window, alongside every still-active input.
        let mut ended = self
            .requests
            .iter()
            .map(|entry| &entry.request)
            .filter(|request| matches!(request.status, AudioInputRequestStatus::Ended { .. }))
            .count();
        while ended > 64 {
            let Some(index) = self
                .requests
                .iter()
                .map(|entry| &entry.request)
                .position(|request| matches!(request.status, AudioInputRequestStatus::Ended { .. }))
            else {
                break;
            };
            self.requests.remove(index);
            ended -= 1;
        }
    }
}

use super::broadcast_producer::MixerCommand;
use super::*;
use crate::music_player::audio_input::{buffered::BufferedInput, format::MIX_FORMAT};
use crate::music_player::zone_audio::{InputEvent, InputLane, ZoneAudioMixer};
use lianyin_share::structs::audio_input::{AudioInputPurpose, ZoneAudioInputs};
use lianyin_share::structs::request::PlaybackSourceOutcome;

/// The existing input preparation owns both ordinary and queue-deletion replies
/// until the same renderer commit (or its original failure/cancellation).
pub(super) enum AudioInputCompletion {
    Unit(ractor::RpcReplyPort<Result<(), PreciseCommitError>>),
    Queue(crate::music_player::types::QueueDeletionReply),
}

impl AudioInputCompletion {
    fn settle(self, state: &ZoneState, result: Result<(), PreciseCommitError>) {
        match self {
            Self::Unit(reply) => {
                let _ = reply.send(result);
            }
            Self::Queue(reply) => Zone::settle_queue_deletion(state, reply, result.err()),
        }
    }
}

pub(super) struct PreparedInput {
    rebuild: bool,
    seek_position_ms: Option<u64>,
    binding: InputBinding,
    input: BufferedInput,
    background: Option<(Uuid, BufferedInput)>,
    background_track: Option<TrackInfo>,
    queue_source: Option<LoadSource>,
    overlay: Option<(InputBinding, Result<BufferedInput, PreciseCommitError>)>,
    eligibility: Vec<crate::music_player::types::DeviceEligibilityResult>,
}

impl PreparedInput {
    fn new(id: Uuid, input: BufferedInput, restart: InputRestart, track_info: TrackInfo) -> Self {
        Self {
            rebuild: false,
            seek_position_ms: None,
            binding: InputBinding {
                id,
                restart,
                track_info,
                position_ms: 0,
            },
            input,
            background: None,
            background_track: None,
            queue_source: None,
            overlay: None,
            eligibility: Vec::new(),
        }
    }
}

fn live_track_info(id: Uuid, title: String) -> TrackInfo {
    TrackInfo {
        id,
        title,
        sample_rate: MIX_FORMAT.rate_hz(),
        bit_depth: lianyin_share::structs::audio_format::BitDepth::Float32,
        channels: MIX_FORMAT.channels as u8,
        ..Default::default()
    }
}

struct InputPreparation {
    id: Uuid,
    grant: crate::music_player::types::PreciseOperationGrant,
    result: tokio::sync::oneshot::Receiver<Result<PreparedInput, PreciseCommitError>>,
    worker: tokio::task::AbortHandle,
    cancellation: tokio_util::sync::CancellationToken,
    retired: bool,
}
impl Drop for InputPreparation {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.worker.abort();
    }
}

impl AudioInputs {
    pub(super) fn background_state(&self, output: PlaybackState) -> PlaybackState {
        self.quiet_background.map_or(output, |quiet| quiet.state)
    }

    pub(super) fn has_held_background(&self) -> bool {
        self.quiet_background.is_some()
    }

    pub(super) fn release_quiet_background(&mut self) -> Option<(PlaybackState, u64)> {
        self.quiet_background
            .take()
            .map(|quiet| (quiet.state, quiet.position_ms))
    }

    pub(super) fn bound_lanes_for_rebuild(&self) -> Option<(&InputBinding, Option<&InputBinding>)> {
        match &self.background {
            BackgroundBinding::Input(binding) if !self.has_held_background() => Some((binding, self.overlay.as_ref())),
            _ => self.overlay.as_ref().map(|binding| (binding, None)),
        }
    }

    fn has_producing_input(&self) -> bool {
        let Some((primary, _)) = self.bound_lanes_for_rebuild() else {
            return false;
        };
        // The separate RAW overlay worker follows its background's clock.
        if self.file_overlays.is_some() {
            return true;
        }
        // A submitted overlay is still bound for handoff until it is heard.
        // An active background is always primary and keeps the mixer running.
        !self.timeline.as_ref().is_some_and(|timeline| {
            let timeline = timeline.lock().unwrap_or_else(|err| err.into_inner());
            timeline
                .overlay_end
                .is_some_and(|(id, frames)| id == primary.id && timeline.submitted_input_frames(id) >= frames)
        })
    }

    pub(super) fn mixing(&self) -> bool {
        self.restoring_overlay.is_none()
            && self.overlay.as_ref().is_some_and(|overlay| {
                self.requests.iter().rev().any(|entry| {
                    entry.request.id == overlay.id && matches!(entry.request.status, AudioInputRequestStatus::Running)
                })
            })
    }

    pub(super) fn has_bindings(&self) -> bool {
        self.overlay.is_some() || matches!(self.background, BackgroundBinding::Input(_))
    }

    pub(super) fn loaded(settings: ZoneMixingSettings) -> Self {
        Self {
            settings,
            ..Default::default()
        }
    }

    pub(super) fn cursor_at(&self, boundary: i64) -> Option<(u64, bool)> {
        self.primary_cursor(|id, base| {
            let timeline = self
                .timeline
                .as_ref()?
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            Some(timeline.cursor_ms(id, base, timeline.presentation_at(boundary)))
        })
    }

    // A held background is independent of the overlay clock. A RAW queue
    // advances on its own execution, even while its overlay has a timeline.
    fn primary_cursor(&self, read: impl FnOnce(Uuid, u64) -> Option<(u64, bool)>) -> Option<(u64, bool)> {
        if let Some(quiet) = self.quiet_background {
            return Some((quiet.position_ms, false));
        }
        if self.file_overlays.is_some() && self.is_queue_background() {
            return None;
        }
        let (id, base) = match &self.background {
            BackgroundBinding::Input(binding) => (binding.id, binding.position_ms),
            BackgroundBinding::Queue | BackgroundBinding::Empty => match self.queue_input {
                Some(id) => (id, self.queue_position_ms),
                None => {
                    let binding = self.overlay.as_ref()?;
                    (binding.id, binding.position_ms)
                }
            },
        };
        read(id, base)
    }

    pub(super) fn clear_mixer_runtime(&mut self) {
        self.reported_file_wait = false;
        self.quiet_background = None;
        self.file_overlays = None;
        self.timeline = None;
        self.queue_input = None;
    }

    pub(super) fn queue_guard_applies(&self) -> bool {
        self.quiet_background.is_none()
            && self
                .committing
                .as_ref()
                .is_none_or(|(_, purpose)| *purpose != AudioInputPurpose::Background)
            && self.is_queue_background()
    }

    pub(super) fn projection(&self, zone_id: ZoneId, instance_id: Uuid) -> ZoneAudioInputs {
        let active = |purpose| {
            self.requests
                .iter()
                .rev()
                .map(|entry| &entry.request)
                .find(|r| r.purpose == purpose && !matches!(r.status, AudioInputRequestStatus::Ended { .. }))
                .cloned()
        };
        ZoneAudioInputs {
            zone_id,
            instance_id,
            revision: self.revision,
            background: active(AudioInputPurpose::Background),
            overlay: active(AudioInputPurpose::Overlay),
            mixing: self.settings,
            latency_muted_outputs: self.latency.muted_outputs(),
            last_changed: self.last_changed.and_then(|id| self.request(id)),
        }
    }
}

impl ZoneState {
    pub(super) fn committed_output_ids(&self) -> &[String] {
        self.zone_audio_hub
            .committed_execution()
            .map_or(&[], |execution| execution.participants.as_slice())
    }

    pub(super) fn output_latency_limit(&self) -> Option<std::num::NonZeroU32> {
        self.audio_inputs
            .settings
            .latency_limit
            .for_outputs(self.device_ids.len())
    }
}

impl Zone {
    pub(super) fn sync_producer_latency(state: &ZoneState) {
        let timing = state.audio_inputs.latency.producer_timing(
            state.committed_output_ids(),
            state.output_latency_limit(),
            crate::music_player::sync::monotonic_clock::monotonic_usec(),
        );
        if let Some(overlays) = &state.audio_inputs.file_overlays {
            overlays.update_participant_mix_lead(timing.file.mix_lead_us);
        }
        if let Some(timeline) = &state.audio_inputs.timeline {
            timeline.lock().unwrap_or_else(|error| error.into_inner()).timing = timing;
        }
    }

    fn apply_latency_setting(state: &mut ZoneState) {
        if let Some(execution) = state.zone_audio_hub.committed_execution() {
            let (id, revision) = (execution.execution_id, execution.authority_revision);
            Self::start_precise_liveness_loop(state, id, revision);
            Self::send_precise_renewals(state);
        } else {
            Self::sync_producer_latency(state);
        }
    }

    fn handoff_busy(state: &ZoneState) -> bool {
        let inputs = &state.audio_inputs;
        inputs.candidate.is_some() || inputs.committing.is_some() || inputs.pending.is_some()
    }

    pub(super) async fn emit_audio_inputs(state: &mut ZoneState) {
        Self::publish_shared_state(state);
        if !Self::handoff_busy(state) {
            for input in state
                .audio_inputs
                .incoming
                .iter()
                .flatten()
                .filter(|p| !p.result.is_empty())
            {
                let _ = state.myself.cast(ZoneMessage::AudioInputPrepared { id: input.id });
            }
        }
        state.audio_inputs.revision = state.audio_inputs.revision.saturating_add(1);
        if let Some(sender) = &state.emit_sender {
            sender
                .audio_inputs_changed(
                    state
                        .audio_inputs
                        .projection(state.zone_id.clone(), state.zone_lifetime_id.as_uuid()),
                )
                .await;
        }
    }

    fn audio_input_error(error: PreciseCommitError) -> AudioInputResult {
        match error {
            PreciseCommitError::SourceFailure(failure) => AudioInputResult::Failed { failure },
            error => AudioInputResult::ExecutionFailed {
                message: error.to_string(),
            },
        }
    }

    fn source_terminal_error(outcome: PlaybackSourceOutcome) -> PreciseCommitError {
        match outcome {
            PlaybackSourceOutcome::Failed(failure) => PreciseCommitError::SourceFailure(failure),
            _ => PreciseCommitError::MissingProducer,
        }
    }

    pub(super) async fn fail_audio_input_candidate(state: &mut ZoneState, error: PreciseCommitError) {
        let id = state
            .audio_inputs
            .pending
            .take()
            .map(|p| p.id)
            .or_else(|| state.audio_inputs.candidate.as_ref().map(|c| c.binding.id));
        state.audio_inputs.candidate = None;
        Self::settle_audio_rebuild(state, Err(error.clone()));
        if let Some(id) = id
            && !state.audio_inputs.is_bound(id)
        {
            state.audio_inputs.finish(id, Self::audio_input_error(error));
            Self::emit_audio_inputs(state).await;
        }
    }

    pub(super) async fn revoke_member_audio_preparation(
        state: &mut ZoneState,
        client: lianyin_share::EndpointId,
        membership_id: Uuid,
    ) -> bool {
        let mut removed = false;
        for index in 0..state.audio_inputs.incoming.len() {
            if let Some(input) =
                state.audio_inputs.incoming[index].take_if(|p| p.grant.revoke_member(client, membership_id))
            {
                state
                    .audio_inputs
                    .finish(input.id, Self::audio_input_error(PreciseCommitError::StaleExecution));
                removed = true;
            }
        }
        let revoked = state
            .audio_inputs
            .pending
            .as_ref()
            .is_some_and(|pending| pending.grant.revoke_member(client, membership_id));
        if revoked {
            Self::fail_audio_input_candidate(state, PreciseCommitError::StaleExecution).await;
        } else if removed {
            Self::emit_audio_inputs(state).await;
        }
        revoked || removed
    }

    fn settle_audio_rebuild(state: &mut ZoneState, result: Result<(), PreciseCommitError>) {
        if let Some(reply) = state.audio_inputs.resume_reply.take() {
            reply.settle(state, result);
        }
    }

    /// Retire the old preparation and answer its caller before admitting a newer intent.
    fn supersede_audio_preparation(state: &mut ZoneState, unbound_result: AudioInputResult) {
        if let Some(id) = state.audio_inputs.pending.take().map(|pending| pending.id)
            && !state.audio_inputs.is_bound(id)
        {
            state.audio_inputs.finish(id, unbound_result);
        }
        Self::settle_audio_rebuild(state, Err(PreciseCommitError::StaleExecution));
    }

    fn accept_audio_request(
        state: &mut ZoneState,
        title: String,
        purpose: AudioInputPurpose,
        source_id: Option<Uuid>,
        source_endpoint_id: Option<iroh::EndpointId>,
    ) -> AudioInputRequest {
        if let Some(old) = state.audio_inputs.incoming[usize::from(purpose == AudioInputPurpose::Overlay)].take() {
            state.audio_inputs.finish(old.id, AudioInputResult::Replaced);
        }
        let request = AudioInputRequest {
            track_id: None,
            target: None,
            id: Uuid::now_v7(),
            source_id,
            source_endpoint_id,
            zone_id: state.zone_id.clone(),
            title,
            purpose,
            status: AudioInputRequestStatus::Preparing,
        };
        state.audio_inputs.accept(request.clone());
        request
    }

    fn spawn_audio_preparation(
        state: &mut ZoneState,
        id: Uuid,
        grant: crate::music_player::types::PreciseOperationGrant,
        cancellation: tokio_util::sync::CancellationToken,
        retired: bool,
        future: impl std::future::Future<Output = Result<PreparedInput, PreciseCommitError>> + Send + 'static,
    ) {
        let (sender, result) = tokio::sync::oneshot::channel();
        let zone = state.myself.clone();
        let worker = tokio::spawn(async move {
            let _ = sender.send(future.await);
            let _ = zone.cast(ZoneMessage::AudioInputPrepared { id });
        });
        let abort = worker.abort_handle();
        state.source_preparation.tasks.register(worker);
        let slot = if !retired && !state.audio_inputs.is_bound(id) {
            let purpose = state.audio_inputs.request(id).expect("accepted input").purpose;
            &mut state.audio_inputs.incoming[usize::from(purpose == AudioInputPurpose::Overlay)]
        } else {
            &mut state.audio_inputs.pending
        };
        *slot = Some(InputPreparation {
            id,
            grant,
            result,
            worker: abort,
            cancellation,
            retired,
        });
    }

    fn can_prepare_audio_input(state: &ZoneState, grant: &PreciseOperationGrant) -> bool {
        (state.source_preparation.replacement.is_none() || Self::handoff_busy(state))
            && grant.matches(
                &state.zone_id,
                Self::current_control_authority_revision(),
                PreciseOperationKind::ModeReplacement,
            )
    }

    pub(super) async fn revoke_overlays(state: &mut ZoneState, client: lianyin_share::EndpointId, membership_id: Uuid) {
        let ids: Vec<_> = state
            .audio_inputs
            .requests
            .iter()
            .filter(|e| {
                e.owner == Some((client, membership_id))
                    && !matches!(e.request.status, AudioInputRequestStatus::Ended { .. })
            })
            .map(|e| e.request.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        for id in ids {
            Self::stop_audio_binding(state, id, AudioInputResult::Stopped);
        }
        Self::finish_idle_audio_producer(state);
        Self::emit_audio_inputs(state).await;
    }

    pub(super) async fn handle_audio_input_message(state: &mut ZoneState, message: ZoneMessage) -> Option<ZoneMessage> {
        #[cfg(not(feature = "local-preview"))]
        let mut member_upload = None;
        let message = match message {
            ZoneMessage::RevokeOverlay { client, membership_id } => {
                Self::revoke_overlays(state, client, membership_id).await;
                return None;
            }
            #[cfg(not(feature = "local-preview"))]
            ZoneMessage::MemberOverlay {
                client,
                membership_id,
                operation,
                reply,
            } => {
                let (message, owner, writer) =
                    Self::handle_member_overlay(state, client, membership_id, operation, reply).await?;
                member_upload = Some((owner, writer));
                message
            }
            #[cfg(feature = "local-preview")]
            ZoneMessage::MemberOverlay { reply, .. } => {
                let _ = reply.send(Err(
                    lianyin_share::structs::zone_control::ZoneAccessError::Unsupported.into()
                ));
                return None;
            }
            other => other,
        };
        match message {
            ZoneMessage::SubmitAudioSource {
                location,
                saved_source,
                purpose,
                grant,
                reply,
            } => {
                if !Self::can_prepare_audio_input(state, &grant) {
                    let _ = reply.send(Err(PreciseCommitError::StaleExecution.into()));
                    return None;
                }
                let (source_id, source_endpoint_id, title) = match saved_source {
                    Some(label) => (Some(label.id), label.endpoint_id, label.name),
                    None => (
                        None,
                        None,
                        match &location {
                            ZoneInputSource::File { path } => std::path::Path::new(path)
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "Audio".into()),
                            ZoneInputSource::Live(_) => "Audio".to_owned(),
                            #[cfg(not(feature = "local-preview"))]
                            ZoneInputSource::SharedFile { .. } => "Audio".to_owned(),
                            ZoneInputSource::Url { url } => url::Url::parse(url)
                                .ok()
                                .and_then(|url| url.host_str().map(str::to_owned))
                                .unwrap_or_else(|| "Radio".into()),
                        },
                    ),
                };
                let request = Self::accept_audio_request(state, title, purpose, source_id, source_endpoint_id);
                #[cfg(not(feature = "local-preview"))]
                if let Some((owner, writer)) = member_upload {
                    let entry = state.audio_inputs.requests.back_mut().expect("just accepted");
                    entry.owner = Some(owner);
                    entry.writer = Some(writer);
                }
                let id = request.id;
                let title = request.title.clone();
                let tasks = state.source_preparation.tasks.clone();
                let cancel = tokio_util::sync::CancellationToken::new();
                let worker_cancel = cancel.clone();
                Self::spawn_audio_preparation(state, id, grant, cancel, false, async move {
                    let (mut input, restart, track_info) = match location {
                        ZoneInputSource::File { path } => {
                            let prepared = crate::music_player::audio_input::decode::prepare_file(
                                path,
                                id,
                                title,
                                0,
                                worker_cancel,
                                &tasks,
                            )
                            .await
                            .map_err(precise_source::PreciseSourceError::into_commit_error)?;
                            let format = prepared.input.format();
                            let input = BufferedInput::decoded(prepared.input, format, &tasks)
                                .map_err(|_| PreciseCommitError::MissingProducer)?;
                            (input, InputRestart::File(prepared.load_source), prepared.track_info)
                        }
                        #[cfg(not(feature = "local-preview"))]
                        ZoneInputSource::SharedFile { file, reader } => {
                            (reader, InputRestart::SharedFile(file), live_track_info(id, title))
                        }
                        ZoneInputSource::Live(source) => (
                            source.subscribe().await.map_err(Self::source_terminal_error)?,
                            InputRestart::Live(source),
                            live_track_info(id, title),
                        ),
                        #[cfg(any(
                            target_os = "linux",
                            target_os = "windows",
                            target_os = "macos",
                            target_os = "android",
                            target_os = "ios"
                        ))]
                        ZoneInputSource::Url { url } => {
                            let live =
                                crate::music_player::audio_input::network::open(source_id.unwrap_or(id), &url, &tasks);
                            let input = live.subscribe().await.map_err(Self::source_terminal_error)?;
                            (input, InputRestart::Live(Arc::new(live)), live_track_info(id, title))
                        }
                        #[cfg(not(any(
                            target_os = "linux",
                            target_os = "windows",
                            target_os = "macos",
                            target_os = "android",
                            target_os = "ios"
                        )))]
                        ZoneInputSource::Url { .. } => return Err(PreciseCommitError::MissingProducer),
                    };
                    input.observe_supply(SourceBufferIdentity::Input { request_id: id });
                    input.prepare().await.map_err(Self::source_terminal_error)?;
                    Ok(PreparedInput::new(id, input, restart, track_info))
                });
                let _ = reply.send(Ok(request));
                Self::emit_audio_inputs(state).await;
            }
            ZoneMessage::GetZoneAudioInputs(reply) => {
                let _ = reply.send(
                    state
                        .audio_inputs
                        .projection(state.zone_id.clone(), state.zone_lifetime_id.as_uuid()),
                );
            }
            ZoneMessage::UpdateInputTrack { id, change, reply } => {
                let active =
                    matches!(&state.audio_inputs.background,BackgroundBinding::Input(binding) if binding.id==id);
                let now = if active {
                    Self::refresh_position_from_clock(state);
                    state.position.current_ms
                } else {
                    0
                };
                let updated = state.audio_inputs.update_track(id, change, now);
                if active && updated.is_some() {
                    Self::emit_player_state_snapshot(state, None).await;
                }
                let _ = reply.send(updated);
            }
            ZoneMessage::GetAudioInput { id, reply } => {
                let _ = reply.send(state.audio_inputs.request(id));
            }
            ZoneMessage::StopAudioInput { id, reply } => {
                Self::stop_audio_binding(state, id, AudioInputResult::Stopped);
                Self::finish_idle_audio_producer(state);
                Self::emit_audio_inputs(state).await;
                let _ = reply.send(state.audio_inputs.request(id));
            }
            ZoneMessage::SetZoneMixing { settings, grant, reply } => {
                let prior_latency = state.audio_inputs.settings.latency_limit;
                let result = if settings.background_percent > 100 {
                    Err(anyhow::anyhow!("background percentage must be at most 100"))
                } else if !grant.matches(
                    &state.zone_id,
                    Self::current_control_authority_revision(),
                    PreciseOperationKind::ModeReplacement,
                ) {
                    Err(PreciseCommitError::StaleExecution.into())
                } else {
                    let previous = state.audio_inputs.settings;
                    state.audio_inputs.settings = settings;
                    match Self::persist_audio_settings(state) {
                        Ok(()) => {
                            if let Some(commands) = &state.audio_inputs.commands {
                                let _ = commands.send(MixerCommand::Settings(settings));
                            }
                            Ok(())
                        }
                        Err(error) => {
                            state.audio_inputs.settings = previous;
                            Err(error)
                        }
                    }
                };
                if result.is_ok() && prior_latency != state.audio_inputs.settings.latency_limit {
                    Self::apply_latency_setting(state);
                }
                Self::emit_audio_inputs(state).await;
                let _ = reply.send(result.map(|_| {
                    state
                        .audio_inputs
                        .projection(state.zone_id.clone(), state.zone_lifetime_id.as_uuid())
                }));
            }

            ZoneMessage::AudioInputPrepared { id } => {
                Self::audio_input_prepared(state, id).await;
            }
            ZoneMessage::AudioInputEvent(producer, event) => {
                // A restored input keeps its request ID, but belongs to a new producer.
                if !Arc::ptr_eq(&producer, &state.producer_stop_flag) {
                    return None;
                }
                let execution = state
                    .zone_audio_hub
                    .committed_execution()
                    .map(|execution| execution.execution_id);
                if let Some(execution) = execution {
                    let scheduled_zone_us = state
                        .audio_inputs
                        .timeline
                        .as_ref()
                        .and_then(|timeline| timeline.try_lock().ok()?.scheduled_input_boundary_us(&event));
                    quality::record(
                        quality::QualityEvent::InputBoundary {
                            execution,
                            event: event.clone(),
                            scheduled_zone_us,
                        },
                        false,
                    );
                }
                if let InputEvent::Started { id, .. } = &event
                    && state.audio_inputs.started(*id, execution)
                {
                    Self::emit_audio_inputs(state).await;
                }
                if let InputEvent::Finished {
                    id,
                    outcome,
                    input_frames,
                    ..
                } = event
                {
                    // Queue EOF belongs to the producer's scoped SourceFinished
                    // and the existing presented-tail / AutoNext owner.
                    if state.audio_inputs.queue_input == Some(id) {
                        return None;
                    }
                    if state.audio_inputs.overlay.as_ref().is_some_and(|b| b.id == id) {
                        if outcome == PlaybackSourceOutcome::Completed
                            && input_frames > 0
                            && let Some(timeline) = &state.audio_inputs.timeline
                        {
                            let submitted = {
                                let mut timeline = timeline.lock().unwrap_or_else(|e| e.into_inner());
                                timeline.overlay_end = Some((id, input_frames));
                                timeline.submitted_input_frames(id) >= input_frames
                            };
                            // EOF settles the request on submission. Keep its binding until
                            // presentation so a handoff can still reopen any queued tail.
                            if submitted {
                                Self::finish_idle_audio_producer(state);
                                if state.audio_inputs.request(id).is_some_and(|request| {
                                    !matches!(request.status, AudioInputRequestStatus::Ended { .. })
                                }) {
                                    state.audio_inputs.finish(id, AudioInputResult::Normal);
                                    Self::emit_audio_inputs(state).await;
                                }
                            }
                            if let Some(boundary) = state.zone_audio_hub.confirmed_presentation_floor() {
                                Self::finish_presented_overlay(state, boundary);
                            }
                            return None;
                        }
                        state.audio_inputs.overlay = None;
                    }
                    if matches!(&state.audio_inputs.background, BackgroundBinding::Input(b) if b.id == id) {
                        state.audio_inputs.background = BackgroundBinding::Empty;
                    }

                    let result = match outcome {
                        PlaybackSourceOutcome::Completed => AudioInputResult::Normal,
                        PlaybackSourceOutcome::Cancelled => AudioInputResult::Stopped,
                        PlaybackSourceOutcome::Failed(failure) => AudioInputResult::Failed { failure },
                    };
                    state.audio_inputs.finish(id, result);
                    Self::finish_idle_audio_producer(state);
                    Self::emit_audio_inputs(state).await;
                }
            }
            other => return Some(other),
        }
        None
    }

    fn stop_audio_binding(state: &mut ZoneState, id: Uuid, result: AudioInputResult) {
        if state
            .audio_inputs
            .restoring_overlay
            .as_ref()
            .is_some_and(|(restoring, _)| *restoring == id)
            && let Some((_, cancel)) = state.audio_inputs.restoring_overlay.take()
        {
            cancel.cancel();
        }
        let cancels_mode = state
            .audio_inputs
            .candidate
            .as_ref()
            .is_some_and(|candidate| candidate.binding.id == id)
            || state
                .audio_inputs
                .pending
                .as_ref()
                .is_some_and(|pending| pending.id == id && pending.retired)
            || state
                .audio_inputs
                .committing
                .as_ref()
                .is_some_and(|(binding, _)| binding.id == id);
        if state
            .audio_inputs
            .committing
            .as_ref()
            .is_some_and(|(binding, _)| binding.id == id)
        {
            state.audio_inputs.committing = None;
        }
        if cancels_mode {
            Self::cancel_audio_supply_candidate(state);
        }
        for slot in &mut state.audio_inputs.incoming {
            if slot.as_ref().is_some_and(|p| p.id == id) {
                *slot = None;
            }
        }
        let stops_preparation = state.audio_inputs.pending.as_ref().is_some_and(|p| p.id == id);
        if stops_preparation {
            state.audio_inputs.pending = None;
        }
        if stops_preparation || cancels_mode {
            Self::settle_audio_rebuild(state, Err(PreciseCommitError::StaleExecution));
        }
        if state
            .audio_inputs
            .candidate
            .as_ref()
            .is_some_and(|p| p.binding.id == id)
        {
            state.audio_inputs.candidate = None;
        }
        if let Some(request) = state.audio_inputs.request(id) {
            if let Some(commands) = &state.audio_inputs.commands {
                let _ = commands.send(MixerCommand::Remove(request.purpose, id));
            }
            state.audio_inputs.finish(id, result);
        }
        if state.audio_inputs.overlay.as_ref().is_some_and(|b| b.id == id) {
            state.audio_inputs.overlay = None;
        }
        if matches!(&state.audio_inputs.background, BackgroundBinding::Input(b) if b.id == id) {
            state.audio_inputs.background = BackgroundBinding::Empty;
            state.audio_inputs.live_program = None;
        }
    }

    fn persist_audio_settings(state: &ZoneState) -> anyhow::Result<()> {
        crate::db::AppDb::get().update_zone_audio_settings(&state.zone_id, state.audio_inputs.settings)
    }

    pub(super) async fn audio_input_prepared(state: &mut ZoneState, id: Uuid) {
        let incoming = state
            .audio_inputs
            .incoming
            .iter()
            .position(|p| p.as_ref().is_some_and(|p| p.id == id));
        let slot = if let Some(index) = incoming {
            if Self::handoff_busy(state) {
                return;
            }
            &mut state.audio_inputs.incoming[index]
        } else {
            &mut state.audio_inputs.pending
        };
        if slot.as_ref().is_none_or(|p| p.id != id) {
            return;
        }
        let mut pending = slot.take().expect("matching input preparation");
        let result = match pending.result.try_recv() {
            Ok(result) => result,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                *slot = Some(pending);
                return;
            }
            Err(_) => Err(PreciseCommitError::MissingProducer),
        };
        let grant = pending.grant.clone();
        let retired = pending.retired;
        pending.cancellation = tokio_util::sync::CancellationToken::new();
        let owner = state
            .audio_inputs
            .requests
            .iter()
            .find(|e| e.request.id == id)
            .and_then(|e| e.owner);
        #[cfg(not(feature = "local-preview"))]
        let authorized = owner.is_none_or(|owner| private::authorize_overlay(&state.zone_id, owner).is_ok());
        #[cfg(feature = "local-preview")]
        let authorized = owner.is_none();
        let result = if authorized && Self::audio_input_operation(state, &grant).is_some() {
            result
        } else {
            Err(PreciseCommitError::StaleExecution)
        };
        let ready = match result {
            Ok(ready) => ready,
            Err(error) => {
                if incoming.is_none() {
                    Self::settle_audio_rebuild(state, Err(error.clone()));
                }
                if !state.audio_inputs.is_bound(id) {
                    state.audio_inputs.finish(id, Self::audio_input_error(error.clone()));
                }
                if retired {
                    Self::fail_audio_supply_preparation(state, error).await;
                }
                Self::finish_idle_audio_producer(state);
                Self::emit_audio_inputs(state).await;
                return;
            }
        };
        // A background can finish or change while an input is preparing. Keep
        // preparation outside the mailbox if its native target changed meanwhile.
        let overlay = state
            .audio_inputs
            .request(id)
            .is_some_and(|request| request.purpose == AudioInputPurpose::Overlay);
        if !retired
            && !ready.rebuild
            && overlay
            && let Some(target) = state.audio_inputs.format
            && !ready.input.matches_mix_format(target.samples, target.layout)
        {
            let tasks = state.source_preparation.tasks.clone();
            Self::spawn_audio_preparation(
                state,
                id,
                grant,
                tokio_util::sync::CancellationToken::new(),
                false,
                async move {
                    let mut ready = ready;
                    ready.input = ready
                        .input
                        .adapted(target.samples, target.layout, &tasks)
                        .map_err(|_| PreciseCommitError::MissingProducer)?;
                    ready.input.prepare().await.map_err(Self::source_terminal_error)?;
                    Ok(ready)
                },
            );
            return;
        }
        if retired {
            Self::install_audio_mixer(state, ready, grant).await;
        } else if !ready.rebuild
            && (state.audio_inputs.file_overlays.is_some() || state.audio_inputs.commands.is_some())
            && overlay
            && state.zone_audio_hub.owned_execution().is_some()
        {
            if state.audio_inputs.commands.is_none() {
                Self::start_file_overlay_producer(state);
            }
            Self::install_prepared_lane(state, ready).await;
        } else {
            if overlay
                && !ready.rebuild
                && matches!(state.playback_intent, PlaybackState::Paused | PlaybackState::Stopped)
                && (Self::playing_queue_music_id(state).is_some()
                    || matches!(state.audio_inputs.background, BackgroundBinding::Input(_)))
            {
                state.audio_inputs.quiet_background = Some(QuietBackground {
                    state: state.playback_intent,
                    position_ms: state.position.current_ms,
                });
            }
            state.audio_inputs.candidate = Some(ready);
            state.playback_intent = PlaybackState::Playing;
            Self::begin_audio_supply_replacement(state, grant).await;
            if state.source_preparation.replacement.is_none() {
                Self::fail_audio_input_candidate(state, PreciseCommitError::StaleExecution).await;
            }
        }
    }

    async fn install_prepared_lane(state: &mut ZoneState, ready: PreparedInput) {
        let id = ready.binding.id;
        let purpose = state.audio_inputs.request(id).expect("accepted input").purpose;
        let PreparedInput { binding, input, .. } = ready;
        let result = state
            .audio_inputs
            .commands
            .as_ref()
            .ok_or(PreciseCommitError::MissingProducer)
            .and_then(|commands| {
                commands
                    .send(MixerCommand::Install(purpose, id, input))
                    .map_err(|_| PreciseCommitError::MissingProducer)
            });
        match result {
            Ok(()) => {
                Self::commit_audio_binding(state, binding, purpose);
            }
            Err(error) => state.audio_inputs.finish(id, Self::audio_input_error(error)),
        }
        Self::emit_audio_inputs(state).await;
    }

    fn commit_audio_binding(state: &mut ZoneState, binding: InputBinding, purpose: AudioInputPurpose) {
        let id = binding.id;
        if purpose == AudioInputPurpose::Overlay
            && state.audio_inputs.quiet_background.is_none()
            && state.audio_inputs.is_queue_background()
            && state.audio_inputs.queue_input.is_none()
            && state.audio_inputs.file_overlays.is_none()
        {
            state.position.total_ms = binding.track_info.duration_ms;
            state.current_track = Some(binding.track_info.clone());
            Self::set_position_snapshot(state, binding.position_ms);
        }
        if purpose == AudioInputPurpose::Background {
            if !matches!(&state.audio_inputs.background, BackgroundBinding::Input(current) if current.id == id) {
                state
                    .source_preparation
                    .select_entry(crate::music_player::selection::next_selection_id());
            }
            if state.audio_inputs.is_queue_background() {
                Self::refresh_position_from_clock(state);
                state.audio_inputs.retained_queue_position = Some(state.position.clone());
            }
            state.audio_inputs.queue_input = None;
            state.audio_inputs.live_program = binding.restart.live_program();
            state.position.total_ms = binding.track_info.duration_ms;
            state.current_track = Some(binding.track_info.clone());
            Self::set_position_snapshot(state, binding.position_ms);
        }
        if purpose == AudioInputPurpose::Overlay
            && let Some((_, cancel)) = state.audio_inputs.restoring_overlay.take()
        {
            cancel.cancel();
        }
        let old = match purpose {
            AudioInputPurpose::Overlay => state.audio_inputs.overlay.replace(binding),
            AudioInputPurpose::Background => {
                match std::mem::replace(&mut state.audio_inputs.background, BackgroundBinding::Input(binding)) {
                    BackgroundBinding::Input(old) => Some(old),
                    BackgroundBinding::Queue | BackgroundBinding::Empty => None,
                }
            }
        };
        if let Some(old) = old
            && old.id != id
        {
            state.audio_inputs.finish(old.id, AudioInputResult::Replaced);
        }
    }

    pub(super) fn start_audio_background_preparation(
        state: &mut ZoneState,
        grant: crate::music_player::types::PreciseOperationGrant,
    ) {
        let Some(mut candidate) = state.audio_inputs.candidate.take() else {
            return;
        };
        let id = candidate.binding.id;
        let purpose = state.audio_inputs.request(id).expect("accepted input").purpose;
        let prepared_position = candidate.binding.position_ms;
        let position = candidate.seek_position_ms.unwrap_or(state.position.current_ms);
        if candidate.rebuild {
            let current = match &state.audio_inputs.background {
                BackgroundBinding::Input(binding) if binding.id == id => Some(binding),
                _ => state.audio_inputs.overlay.as_ref().filter(|binding| binding.id == id),
            };
            if let Some(binding) = current {
                candidate.binding = binding.clone();
            }
            if purpose == AudioInputPurpose::Background {
                if let Some(position) = candidate.seek_position_ms {
                    candidate.binding.position_ms = position;
                }
            }
        }
        let rebuild_overlay = if purpose == AudioInputPurpose::Background {
            state.audio_inputs.overlay.clone()
        } else {
            None
        };
        let resume = matches!(
            Self::audio_input_operation(state, &grant),
            Some(PreciseOperationKind::Resume | PreciseOperationKind::Play)
        );
        let mix_background =
            purpose == AudioInputPurpose::Overlay && (state.audio_inputs.quiet_background.is_none() || resume);
        let independent_background = match &state.audio_inputs.background {
            BackgroundBinding::Input(binding) if mix_background => Some(binding.clone()),
            _ => None,
        };
        let music_id = mix_background.then(|| Self::playing_queue_music_id(state)).flatten();
        let queue_candidate = Self::current_queue_candidate(state);
        let retained = music_id
            .as_ref()
            .and_then(|id| Self::retained_precise_source_for_music(state, id));
        let endpoint = state.endpoint_server.clone();
        let preference = state.source_preference;
        let tasks = state.source_preparation.tasks.clone();
        let manager = state.device_manager.clone();
        let zone_id = state.zone_id.clone();
        let device_ids = state.device_ids.clone();
        Self::spawn_audio_preparation(
            state,
            id,
            grant,
            tokio_util::sync::CancellationToken::new(),
            true,
            async move {
                if candidate.rebuild {
                    // Files reopen at the settled position. Live inputs already
                    // own a prepared subscription, which must survive handoff.
                    if candidate.binding.position_ms != prepared_position
                        && !matches!(candidate.binding.restart, InputRestart::Live(_))
                    {
                        candidate.input = Self::prepare_bound_input(&candidate.binding, &tasks).await?;
                    }
                }
                let prepared_overlay = candidate.overlay.take();
                if let Some(binding) = rebuild_overlay {
                    let input = match prepared_overlay {
                        Some((previous, input))
                            if previous.id == binding.id
                                && (previous.position_ms == binding.position_ms
                                    || matches!(binding.restart, InputRestart::Live(_))) =>
                        {
                            input
                        }
                        _ => Self::prepare_bound_input(&binding, &tasks).await,
                    };
                    candidate.overlay = Some((binding, input));
                }
                if let Some(binding) = independent_background {
                    let input = Self::prepare_bound_input(&binding, &tasks).await?;
                    candidate.background = Some((binding.id, input));
                    candidate.background_track = Some(binding.track_info);
                } else if let Some(music_id) = music_id {
                    let music = Self::lookup_source_music(&music_id, queue_candidate.as_ref())?;
                    let source = match retained {
                        Some(selected) => selected,
                        None => {
                            Self::resolve_load_source_with_endpoint(
                                endpoint.as_ref(),
                                &music_id,
                                &music,
                                preference,
                                queue_candidate.as_ref(),
                            )
                            .await?
                        }
                    };
                    let prepared = precise_source::prepare_precise_source(source, &music, Some(position), &tasks)
                        .await
                        .map_err(precise_source::PreciseSourceError::into_commit_error)?;
                    let format = prepared.input.format();
                    let mut input = BufferedInput::decoded(prepared.input, format, &tasks)
                        .map_err(|_| PreciseCommitError::MissingProducer)?;
                    input.prepare().await.map_err(Self::source_terminal_error)?;
                    candidate.background = Some((Uuid::now_v7(), input));
                    candidate.queue_source = Some(prepared.load_source);
                    candidate.background_track = Some(prepared.track_info);
                }
                let manager = manager.ok_or(PreciseCommitError::NoReadyParticipants)?;
                candidate.eligibility = call!(manager, |reply| DeviceManagerMessage::GetDeviceEligibility {
                    zone_id,
                    device_ids,

                    reply
                })
                .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
                Ok(candidate)
            },
        );
    }

    async fn install_audio_mixer(
        state: &mut ZoneState,
        mut ready: PreparedInput,
        grant: crate::music_player::types::PreciseOperationGrant,
    ) {
        let id = ready.binding.id;
        let purpose = state.audio_inputs.request(id).expect("accepted input").purpose;
        if let Some(position) = ready.seek_position_ms {
            Self::set_position_snapshot(state, position);
        }
        Self::apply_supply_sync_eligibility(state, std::mem::take(&mut ready.eligibility));
        if purpose == AudioInputPurpose::Background || ready.background.is_some() {
            state.audio_inputs.quiet_background = None;
        }
        Self::reset_precise_producer(state);
        state.audio_inputs.file_overlays = None;
        if state.audio_inputs.quiet_background.is_none() {
            state.precise_source = ready.queue_source.take();
            state.precise_source_candidate = state
                .precise_source
                .as_ref()
                .and_then(|_| Self::current_queue_candidate(state));
        }
        let program = if purpose == AudioInputPurpose::Overlay {
            match &state.audio_inputs.background {
                BackgroundBinding::Input(binding) => binding.restart.live_program(),
                BackgroundBinding::Queue => ready.background.as_ref().and_then(|(_, input)| input.live_program()),
                BackgroundBinding::Empty => None,
            }
        } else {
            None
        };
        Self::disqualify_completed_file_hash(state);
        let master = ready.background.as_ref().map_or(&ready.input, |(_, input)| input);
        let layout = master.channel_layout();
        let (profile, format) =
            super::precise_source::SourcePolicy::for_zone(state).master_format(master.format(), layout);
        ready.input = match ready.input.adapted(format, layout, &state.source_preparation.tasks) {
            Ok(input) => input,
            Err(_) => {
                Self::settle_audio_rebuild(state, Err(PreciseCommitError::MissingProducer));
                Self::fail_audio_supply_preparation(state, PreciseCommitError::MissingProducer).await;
                return;
            }
        };
        let mut mixer = ZoneAudioMixer::new(format);
        mixer.set_enabled(true);
        mixer.set_duck_gain(f32::from(state.audio_inputs.settings.background_percent) / 100.0);
        if let Some((binding, input)) = ready.overlay.take() {
            match input.and_then(|input| {
                input
                    .adapted(format, layout, &state.source_preparation.tasks)
                    .map_err(|_| PreciseCommitError::MissingProducer)
            }) {
                Ok(input) => {
                    mixer.install(InputLane::Overlay, binding.id, input);
                    state.audio_inputs.overlay = Some(binding);
                }
                Err(error) => {
                    if state
                        .audio_inputs
                        .overlay
                        .as_ref()
                        .is_some_and(|current| current.id == binding.id)
                    {
                        state.audio_inputs.overlay = None;
                    }
                    state.audio_inputs.finish(binding.id, Self::audio_input_error(error));
                }
            }
        }
        let mut queue_input = None;
        if let Some((id, input)) = ready.background.take() {
            let Ok(input) = input.adapted(format, layout, &state.source_preparation.tasks) else {
                Self::settle_audio_rebuild(state, Err(PreciseCommitError::MissingProducer));
                Self::fail_audio_supply_preparation(state, PreciseCommitError::MissingProducer).await;
                return;
            };
            if state.precise_source.is_some() {
                queue_input = Some(id);
                state.audio_inputs.queue_position_ms = state.position.current_ms;
            }
            mixer.install(InputLane::Background, id, input);
        }
        mixer.install(purpose, id, ready.input);
        state.audio_inputs.format = Some(ProducerFormat {
            samples: format,
            layout,
            profile,
        });
        let producer = super::broadcast_producer::ZoneBroadcastProducer::start_mixer(
            mixer,
            profile,
            queue_input,
            state.producer_stop_flag.clone(),
            state.producer_push_gate.clone(),
            state.zone_audio_hub.producer_origin_handle(),
            state.myself.clone(),
            state.zone_audio_hub.new_producer_terminal_scope_slot(),
        );
        state.audio_inputs.commands = Some(producer.commands);
        state.audio_inputs.timeline = Some(producer.timeline);
        state.audio_inputs.producer_prefix = Some(producer.prefix);
        Self::sync_producer_latency(state);
        state.audio_inputs.queue_input = queue_input;
        state.audio_inputs.live_program = program;
        state.audio_inputs.producer_id = queue_input.is_none().then(Uuid::now_v7);
        state.audio_inputs.committing = Some((ready.binding, purpose));
        state.audio_broadcaster = Some(producer.chunk_tx);
        state.producer_handle = Some(producer.handle);
        let display = ready.background_track.or_else(|| {
            state
                .audio_inputs
                .committing
                .as_ref()
                .map(|(binding, _)| binding.track_info.clone())
        });
        if state.audio_inputs.quiet_background.is_none() {
            state.current_track = display;
        }
        let metadata = Self::producer_transport_metadata(state);
        let result = match metadata {
            Some(metadata) => {
                Self::rebuild_zone_audio_timeline(state, metadata, Self::monotonic_ms());
                Self::start_audio_supply_renderer(state, grant)
            }
            None => Err(PreciseCommitError::MissingProducer),
        };
        if let Err(error) = result {
            Self::finish_audio_mixer_commit(state, Err(error)).await;
        }
    }

    pub(super) async fn finish_audio_mixer_commit(state: &mut ZoneState, result: Result<(), PreciseCommitError>) {
        if let Some((binding, purpose)) = state.audio_inputs.committing.take() {
            let reply_result = result.clone();
            match result {
                Ok(()) => {
                    Self::commit_audio_binding(state, binding, purpose);

                    if let Err(error) = Self::persist_audio_settings(state) {
                        tracing::warn!(%error, "audio settings persistence failed");
                    }
                    match Self::commit_zone_owner_projection(state).await {
                        Ok(receipt) => {
                            if let Err(error) = Self::publish_zone_owner_commit(state, &receipt).await {
                                tracing::warn!(?error, "audio owner publication failed");
                            }
                        }
                        Err(error) => tracing::warn!(%error, "audio owner commit failed"),
                    }
                }
                Err(error) => {
                    if !state.audio_inputs.is_bound(binding.id) {
                        state.audio_inputs.finish(binding.id, Self::audio_input_error(error));
                    }
                }
            }
            Self::settle_audio_rebuild(state, reply_result);
            Self::emit_audio_inputs(state).await;
        }
    }
}

impl Zone {
    pub(super) fn audio_input_operation(
        state: &ZoneState,
        grant: &crate::music_player::types::PreciseOperationGrant,
    ) -> Option<PreciseOperationKind> {
        [
            PreciseOperationKind::ModeReplacement,
            PreciseOperationKind::Resume,
            PreciseOperationKind::Play,
            PreciseOperationKind::Seek,
            PreciseOperationKind::Restore,
            PreciseOperationKind::TrackReplacement,
        ]
        .into_iter()
        .find(|operation| grant.matches(&state.zone_id, Self::current_control_authority_revision(), *operation))
    }

    fn finish_presented_overlay(state: &mut ZoneState, boundary: i64) {
        let Some(binding) = &state.audio_inputs.overlay else {
            return;
        };
        let id = binding.id;
        let Some(timeline) = &state.audio_inputs.timeline else {
            return;
        };
        let reached = {
            let timeline = timeline.lock().unwrap_or_else(|e| e.into_inner());
            timeline.overlay_presented(id, timeline.presentation_at(boundary))
        };
        if reached {
            state.audio_inputs.overlay = None;
            Self::finish_idle_audio_producer(state);
        }
    }

    pub(super) fn prune_audio_input_timeline(state: &mut ZoneState) {
        let Some(boundary) = state.zone_audio_hub.confirmed_presentation_floor() else {
            return;
        };
        let inputs = &mut state.audio_inputs;
        let Some(timeline) = &inputs.timeline else {
            return;
        };
        let mut timeline = timeline.lock().unwrap_or_else(|error| error.into_inner());
        let at = timeline.presentation_at(boundary);
        let ended = inputs
            .overlay
            .take_if(|binding| timeline.overlay_presented(binding.id, at));
        timeline.retain_from(at);
        timeline.retain_inputs(|id| {
            inputs.is_bound(id)
                || inputs.queue_input == Some(id)
                || inputs.committing.as_ref().is_some_and(|(binding, _)| binding.id == id)
        });
        drop(timeline);
        if ended.is_some() {
            Self::finish_idle_audio_producer(state);
        }
    }

    pub(super) fn settle_audio_input_positions(
        state: &mut ZoneState,
        cursor: &mut crate::music_player::types::FrozenPreciseCursor,
    ) {
        let Some(boundary) = cursor.presentation_boundary_zone_us else {
            return;
        };
        let inputs = &mut state.audio_inputs;
        let timeline = inputs.timeline.take();
        let presented = timeline.as_ref().map(|timeline| {
            let timeline = timeline.lock().unwrap_or_else(|e| e.into_inner());
            let at = timeline.presentation_at(boundary);
            (timeline, at)
        });
        if let Some((position, _)) = inputs.primary_cursor(|id, base| {
            let (timeline, at) = presented.as_ref()?;
            Some(timeline.cursor_ms(id, base, *at))
        }) {
            cursor.position_ms = position;
        }
        let Some((mut timeline, at)) = presented else {
            return;
        };
        let settle = |binding: &mut InputBinding| {
            binding.position_ms = timeline.cursor_ms(binding.id, binding.position_ms, at).0;
        };
        if let BackgroundBinding::Input(binding) = &mut inputs.background {
            settle(binding);
        }
        let ended = inputs
            .overlay
            .take_if(|binding| timeline.overlay_presented(binding.id, at));
        if let Some(binding) = &mut inputs.overlay {
            settle(binding);
        }
        timeline.retain_from(at);
        drop(timeline);
        inputs.queue_position_ms = cursor.position_ms;
        if ended.is_some() {
            Self::finish_idle_audio_producer(state);
        }
    }

    async fn prepare_bound_input(
        binding: &InputBinding,
        tasks: &crate::music_player::http_range_reader::SourceWorkerTasks,
    ) -> Result<BufferedInput, PreciseCommitError> {
        let mut input = match &binding.restart {
            InputRestart::File(source) => {
                let metadata = precise_source::SourceMetadata::from_track(binding.id, &binding.track_info);
                let prepared = precise_source::prepare_audio_source(
                    source.clone(),
                    metadata,
                    Some(binding.position_ms),
                    tokio_util::sync::CancellationToken::new(),
                    tasks,
                )
                .await
                .map_err(precise_source::PreciseSourceError::into_commit_error)?;
                let format = prepared.input.format();
                BufferedInput::decoded(prepared.input, format, tasks)
                    .map_err(|_| PreciseCommitError::MissingProducer)?
            }
            #[cfg(not(feature = "local-preview"))]
            InputRestart::SharedFile(file) => file.reopen(binding.position_ms, tasks).await.map_err(|_| {
                PreciseCommitError::SourceFailure(crate::music_player::audio_input::peer_read_failure())
            })?,
            InputRestart::Live(source) => source.subscribe().await.map_err(Self::source_terminal_error)?,
        };
        input.observe_supply(SourceBufferIdentity::Input { request_id: binding.id });
        // A rebuilt live lane already has a format. Preserve any ready data
        // without making the other lane wait for a station that is reconnecting.
        if matches!(binding.restart, InputRestart::Live(_)) {
            let _ = input.poll_frame();
        } else {
            // Preserve the terminal result for the mixer when a file has ended.
            let _ = input.prepare().await;
        }
        Ok(input)
    }

    pub(super) async fn prepare_bound_audio_rebuild(
        binding: InputBinding,
        overlay: Option<InputBinding>,
        seek_position_ms: Option<u64>,
        tasks: &crate::music_player::http_range_reader::SourceWorkerTasks,
    ) -> Result<PreparedInput, PreciseCommitError> {
        let input = Self::prepare_bound_input(&binding, tasks).await?;
        let overlay = match overlay {
            Some(binding) => {
                let input = Self::prepare_bound_input(&binding, tasks).await;
                Some((binding, input))
            }
            None => None,
        };
        Ok(PreparedInput {
            rebuild: true,
            seek_position_ms,
            binding,
            input,
            background: None,
            background_track: None,
            queue_source: None,
            overlay,
            eligibility: Vec::new(),
        })
    }

    pub(super) async fn install_bound_supply_inputs(
        state: &mut ZoneState,
        mut ready: PreparedInput,
        eligibility: Vec<crate::music_player::types::DeviceEligibilityResult>,
        grant: PreciseOperationGrant,
    ) {
        ready.eligibility = eligibility;
        Self::install_audio_mixer(state, ready, grant).await;
    }

    pub(super) fn restore_overlay_for_background(state: &mut ZoneState) {
        let Some(binding) = state.audio_inputs.overlay.clone() else {
            return;
        };
        if state.audio_inputs.file_overlays.is_some() && state.audio_inputs.commands.is_none() {
            Self::start_file_overlay_producer(state);
        }
        let Some(commands) = state.audio_inputs.commands.clone() else {
            return;
        };
        let Some(target) = state.audio_inputs.format else {
            return;
        };
        let cancellation = tokio_util::sync::CancellationToken::new();
        state.audio_inputs.restoring_overlay = Some((binding.id, cancellation.clone()));
        let tasks = state.source_preparation.tasks.clone();
        let zone = state.myself.clone();
        let producer = state.producer_stop_flag.clone();
        let worker = tokio::spawn(async move {
            let restore = async {
                let input = Self::prepare_bound_input(&binding, &tasks)
                    .await
                    .map_err(|error| match error {
                        PreciseCommitError::SourceFailure(failure) => PlaybackSourceOutcome::Failed(failure),
                        _ => crate::music_player::audio_input::buffered::unobserved_failure(),
                    })?;
                let mut input = input
                    .adapted(target.samples, target.layout, &tasks)
                    .map_err(|_| crate::music_player::audio_input::buffered::unobserved_failure())?;
                input.prepare().await?;
                Ok::<_, PlaybackSourceOutcome>(input)
            };
            let result = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return,
                result = restore => result,
            };
            match result {
                Ok(input) => {
                    let _ = commands.send(MixerCommand::RestoreOverlay(binding.id, input, cancellation));
                }
                Err(outcome) => {
                    if !cancellation.is_cancelled() {
                        let _ = zone.cast(ZoneMessage::AudioInputEvent(
                            producer,
                            InputEvent::Finished {
                                id: binding.id,
                                lane: InputLane::Overlay,
                                last_frame: None,
                                input_frames: 0,
                                outcome,
                            },
                        ));
                    }
                }
            }
        });
        state.source_preparation.tasks.register(worker);
    }

    pub(super) fn start_bound_audio_rebuild(
        state: &mut ZoneState,
        grant: PreciseOperationGrant,
        reply: Option<AudioInputCompletion>,
        seek_position_ms: Option<u64>,
    ) {
        if Self::audio_input_operation(state, &grant).is_none()
            || state.source_preparation.replacement.is_some()
            || state.zone_audio_hub.teardown_transaction().is_some()
        {
            if let Some(reply) = reply {
                reply.settle(state, Err(PreciseCommitError::StaleExecution));
            }
            return;
        }
        let Some((binding, extra_overlay)) = state.audio_inputs.bound_lanes_for_rebuild() else {
            if let Some(reply) = reply {
                reply.settle(state, Err(PreciseCommitError::MissingProducer));
            }
            return;
        };
        let mut binding = binding.clone();
        let extra_overlay = extra_overlay.cloned();
        if matches!(state.audio_inputs.background, BackgroundBinding::Input(_)) {
            if let Some(position) = seek_position_ms {
                binding.position_ms = position;
            }
        }
        let id = binding.id;
        let tasks = state.source_preparation.tasks.clone();
        Self::supersede_audio_preparation(state, AudioInputResult::Replaced);
        state.audio_inputs.resume_reply = reply;
        Self::spawn_audio_preparation(
            state,
            id,
            grant,
            tokio_util::sync::CancellationToken::new(),
            false,
            async move { Self::prepare_bound_audio_rebuild(binding, extra_overlay, seek_position_ms, &tasks).await },
        );
    }

    // While a greeting owns the output, seeking the held background must
    // update its cursor without starting a new execution.
    fn controls_bound_input(state: &ZoneState) -> bool {
        state.audio_inputs.has_bindings()
            && state.source_preparation.replacement.is_none()
            && state.zone_audio_hub.teardown_transaction().is_none()
            && (state.audio_inputs.has_held_background() || Self::playing_queue_music_id(state).is_none())
    }

    pub(super) async fn handle_audio_input_control(state: &mut ZoneState, message: ZoneMessage) -> Option<ZoneMessage> {
        if matches!(&message, ZoneMessage::Pause | ZoneMessage::Stop) {
            for preparing in std::mem::take(&mut state.audio_inputs.incoming).into_iter().flatten() {
                state.audio_inputs.finish(preparing.id, AudioInputResult::Stopped);
            }
            Self::supersede_audio_preparation(state, AudioInputResult::Stopped);
            if let Some(candidate) = state.audio_inputs.candidate.take() {
                if !state.audio_inputs.is_bound(candidate.binding.id) {
                    state
                        .audio_inputs
                        .finish(candidate.binding.id, AudioInputResult::Stopped);
                }
            }
            if matches!(&message, ZoneMessage::Stop) {
                let ids: Vec<_> = state
                    .audio_inputs
                    .requests
                    .iter()
                    .map(|entry| &entry.request)
                    .filter(|r| {
                        !matches!(r.status, AudioInputRequestStatus::Ended { .. }) || state.audio_inputs.is_bound(r.id)
                    })
                    .map(|r| r.id)
                    .collect();
                for id in ids {
                    Self::stop_audio_binding(state, id, AudioInputResult::Stopped);
                }
            }
            Self::emit_audio_inputs(state).await;
        }
        if matches!(
            &message,
            ZoneMessage::SelectTrack { .. }
                | ZoneMessage::NextAuthorized { .. }
                | ZoneMessage::PreviousAuthorized { .. }
                | ZoneMessage::NavigateTo { .. }
                | ZoneMessage::LoadMusicListAuthorized { .. }
        ) {
            if let Some(id) = state.audio_inputs.overlay.as_ref().map(|b| b.id) {
                Self::stop_audio_binding(state, id, AudioInputResult::Stopped);
            }
            if let BackgroundBinding::Input(binding) = &state.audio_inputs.background {
                let id = binding.id;
                Self::stop_audio_binding(state, id, AudioInputResult::Replaced);
            }
            for preparing in std::mem::take(&mut state.audio_inputs.incoming).into_iter().flatten() {
                state.audio_inputs.finish(preparing.id, AudioInputResult::Stopped);
            }
            if let Some(pending) = state.audio_inputs.pending.take() {
                if !state.audio_inputs.is_bound(pending.id) {
                    state.audio_inputs.finish(pending.id, AudioInputResult::Stopped);
                }
            }
            state.audio_inputs.candidate = None;
            state.audio_inputs.background = BackgroundBinding::Queue;
            state.audio_inputs.retained_queue_position = None;
            Self::emit_audio_inputs(state).await;
        }
        let message = match message {
            ZoneMessage::SeekAuthorized {
                position_ms,
                grant: Some(grant),
                reply,
            } if Self::controls_bound_input(state) => {
                if !Self::playback_source_projection(state).can_seek {
                    let _ = reply.send(Err(PreciseCommitError::SelectionPreparation(
                        "current input cannot seek".into(),
                    )));
                } else if Self::audio_input_operation(state, &grant).is_none() {
                    let _ = reply.send(Err(PreciseCommitError::StaleExecution));
                } else if state.audio_inputs.has_held_background()
                    || (matches!(state.playback_state, PlaybackState::Paused | PlaybackState::Stopped)
                        && state.audio_inputs.pending.is_none()
                        && state.audio_inputs.incoming.iter().all(Option::is_none))
                {
                    Self::disqualify_completed_file_hash(state);
                    Self::set_position_snapshot(state, position_ms);
                    if let Some(quiet) = &mut state.audio_inputs.quiet_background {
                        quiet.position_ms = state.position.current_ms;
                    }
                    if let BackgroundBinding::Input(binding) = &mut state.audio_inputs.background {
                        binding.position_ms = state.position.current_ms;
                    } else if state.audio_inputs.is_queue_background() {
                        let music_id = Self::playing_queue_music_id(state);
                        Self::save_playback_state(state, music_id).await;
                    }
                    Self::emit_player_state_snapshot(state, None).await;
                    let _ = reply.send(Ok(()));
                } else {
                    Self::start_bound_audio_rebuild(
                        state,
                        grant,
                        Some(AudioInputCompletion::Unit(reply)),
                        Some(position_ms),
                    );
                }
                return None;
            }
            ZoneMessage::PlayAuthorized {
                grant: Some(grant),
                reply,
            } if Self::controls_bound_input(state)
                && (state.audio_inputs.has_held_background()
                    || Self::precise_runtime_readiness(state) != PreciseRuntimeReadiness::Current) =>
            {
                let target = state.source_preparation.seek_target();
                Self::start_bound_audio_rebuild(state, grant, Some(AudioInputCompletion::Unit(reply)), target);
                return None;
            }
            other => other,
        };
        Some(message)
    }
}

impl Zone {
    pub(super) async fn cancel_audio_for_selection(state: &mut ZoneState) {
        Self::settle_audio_rebuild(state, Err(PreciseCommitError::StaleExecution));
        let ids: Vec<_> = state
            .audio_inputs
            .requests
            .iter()
            .map(|entry| &entry.request)
            .filter(|request| !matches!(request.status, AudioInputRequestStatus::Ended { .. }))
            .map(|request| request.id)
            .collect();
        for id in ids {
            Self::stop_audio_binding(state, id, AudioInputResult::Stopped);
        }
        state.audio_inputs.background = BackgroundBinding::Queue;
        state.audio_inputs.retained_queue_position = None;
        Self::emit_audio_inputs(state).await;
    }
}

impl Zone {
    pub(super) fn finish_idle_audio_producer(state: &mut ZoneState) {
        if state.audio_inputs.queue_input.is_none()
            && state.audio_inputs.pending.is_none()
            && state.audio_inputs.incoming.iter().all(Option::is_none)
            && state.audio_inputs.candidate.is_none()
            && !state.audio_inputs.has_producing_input()
            && let Some(commands) = state.audio_inputs.commands.take()
        {
            let _ = commands.send(MixerCommand::Finish);
        }
    }
}

impl Zone {
    /// Called only after the old background's presented tail and continuation
    /// have passed the existing AutoNext gates.
    pub(super) fn continue_overlay_after_background(state: &mut ZoneState, grant: PreciseOperationGrant) -> bool {
        if Self::auto_next_index(state).is_some()
            || state.audio_inputs.overlay.is_none()
            || state.playback_intent != PlaybackState::Playing
            || Self::audio_input_operation(state, &grant).is_none()
        {
            return false;
        }
        state.audio_inputs.background = BackgroundBinding::Empty;
        state.audio_inputs.queue_input = None;
        state.is_transitioning = false;
        Self::start_bound_audio_rebuild(state, grant, None, None);
        true
    }

    pub(super) async fn finish_presented_producer(state: &mut ZoneState, revision: u64) {
        if state.audio_inputs.producer_id.is_some() {
            state.playback_intent = state.audio_inputs.background_state(PlaybackState::Stopped);
            let reason = if state.playback_intent == PlaybackState::Paused {
                PreciseTeardownReason::Pause
            } else {
                PreciseTeardownReason::Stop
            };
            if let Err(error) = Self::begin_precise_teardown(state, reason) {
                tracing::error!(zone = %state.name, ?error, "Finished audio input teardown could not start");
                Self::fail_precise_successor(state).await;
            }
            return;
        }
        Self::publish_completed_precise_file_hash(state);
        state.is_transitioning = true;
        Self::begin_precise_replacement(
            state,
            ZoneMessage::AutoNext {
                control_authority_revision: revision,
            },
        )
        .await;
    }

    pub(super) fn current_producer_id(state: &ZoneState) -> Option<Uuid> {
        state
            .audio_inputs
            .producer_id
            .or_else(|| state.current_track.as_ref().map(|track| track.id))
    }

    pub(super) fn has_producer_source(state: &ZoneState) -> bool {
        state.audio_inputs.producer_id.is_some() || state.precise_source.is_some()
    }

    pub(super) fn producer_transport_metadata(state: &ZoneState) -> Option<TransportProfileMetadata> {
        if let Some(format) = &state.audio_inputs.format {
            return Some(format.profile.metadata(format.samples, format.layout));
        }
        let track = state.current_track.as_ref()?;
        if track.sample_rate == 0 || track.channels == 0 {
            return None;
        }
        let channels = u16::from(track.channels);
        let native = SyncSampleFormat::new(track.sample_rate, 32, channels);
        let layout = ChannelLayout::from_mono_or_stereo(channels);
        let (profile, format) = super::precise_source::SourcePolicy::for_zone(state).master_format(native, layout);
        Some(profile.metadata(format, layout))
    }

    pub(super) fn playing_queue_music_id(state: &ZoneState) -> Option<MusicId> {
        state
            .audio_inputs
            .is_queue_background()
            .then(|| {
                state
                    .current_index
                    .and_then(|index| Self::active_music_id_at(state, index))
            })
            .flatten()
    }

    pub(super) fn producer_queue_candidate(state: &ZoneState) -> Option<super::queue_deletion::QueueCandidateIdentity> {
        state
            .audio_inputs
            .queue_guard_applies()
            .then(|| Self::current_queue_candidate(state))
            .flatten()
    }

    pub(super) fn playback_source_projection(
        state: &ZoneState,
    ) -> lianyin_share::structs::player_state::PlaybackSourceProjection {
        use lianyin_share::structs::audio_input::{AudioSourceKind, QueueAudioSource};
        use lianyin_share::structs::player_state::{
            PlaybackBackgroundIdentity, PlaybackSourceProjection, PlaybackState,
        };
        let live_program = if matches!(state.playback_state, PlaybackState::Stopped | PlaybackState::Error) {
            None
        } else {
            state
                .audio_inputs
                .live_program
                .as_ref()
                .and_then(|program| program.borrow().clone())
        };
        match &state.audio_inputs.background {
            BackgroundBinding::Input(binding) => PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Input { id: binding.id },
                can_seek: !matches!(&binding.restart, InputRestart::Live(_)),
                live_program: state
                    .audio_inputs
                    .track()
                    .map(|track| track.program.clone())
                    .or(live_program),
            },
            BackgroundBinding::Queue if Self::playing_queue_music_id(state).is_some() => PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Queue,
                can_seek: !matches!(
                    &state.precise_source,
                    Some(LoadSource::QueueAudio {
                        source: QueueAudioSource::Link { .. }
                            | QueueAudioSource::Saved {
                                kind: AudioSourceKind::Network | AudioSourceKind::SystemAudio,
                                ..
                            },
                        ..
                    })
                ),
                live_program,
            },
            BackgroundBinding::Queue | BackgroundBinding::Empty => PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Idle,
                can_seek: false,
                live_program: None,
            },
        }
    }
}
