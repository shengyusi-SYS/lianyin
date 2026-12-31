//! Zone 辅助方法
//!
//! 包含音轨加载、播放列表管理、状态持久化等辅助功能。

use std::time::{Duration, Instant};

use anyhow::Result;
use lianyin_share::structs::music::{MusicId, MusicListEntryId};
use lianyin_share::structs::music_list::{ListKind, MusicList, SourceType};
use lianyin_share::structs::player_state::{
    PlaybackControlAction, PlaybackControlProjection, PlaybackPosition, PlayerState, PrecisePlaybackProgress,
};
use lianyin_share::structs::query::PlayCursor;
use ractor::call;

use super::state::PauseReason;
use super::tracks::QueueEntryRemoval;
use super::{Zone, ZoneState};
use crate::music_player::sync::monotonic_clock::monotonic_usec;
use crate::music_player::types::{
    CommittedPreciseExecution, PlaybackLoopMode, PlaybackOrderMode, PlaybackState, PreciseCommitError,
    PreciseOperationGrant, PreciseOperationKind, TrackInfo, ZoneMessage,
};

/// One reading for the persisted file cursor, the progress event and the controls.
/// Display-only overrides never feed back into the cursor used for resume.
#[derive(Default)]
pub(super) struct PlaybackSample {
    pub(super) position: PlaybackPosition,
    pub(super) progress: Option<PrecisePlaybackProgress>,
    pub(super) file_wait: bool,
}

impl PlaybackSample {
    pub(super) fn for_display(mut self, state: &ZoneState) -> Self {
        if let Some(target) = state.source_preparation.seek_target() {
            self.file_wait = false;
            self.position.current_ms = target;
            if let Some(progress) = &mut self.progress {
                progress.advancing = false;
            }
        }
        state
            .audio_inputs
            .project_track_position(&mut self.position, &mut self.progress);
        self
    }
}

impl Zone {
    pub(super) fn set_runtime_playback_loop_mode(state: &mut ZoneState, loop_mode: PlaybackLoopMode) {
        state.loop_mode = loop_mode;
    }

    pub(super) async fn set_runtime_playback_order_mode(state: &mut ZoneState, order_mode: PlaybackOrderMode) {
        state.playback_order_mode = order_mode;
    }

    pub(super) fn clamp_position(total_ms: u64, position_ms: u64) -> u64 {
        if total_ms > 0 {
            position_ms.min(total_ms)
        } else {
            position_ms
        }
    }

    pub(super) fn set_position_snapshot(state: &mut ZoneState, position_ms: u64) {
        let clamped = Self::clamp_position(state.position.total_ms, position_ms);
        state.position.current_ms = clamped;
        state.position_anchor_ms = clamped;
    }

    pub(super) fn resume_position_ms(state: &ZoneState) -> u64 {
        state
            .source_preparation
            .seek_target()
            .unwrap_or(state.position.current_ms)
    }

    pub(super) fn confirm_presented_seek(state: &mut ZoneState) -> bool {
        if state.source_preparation.seek_target().is_none() {
            return false;
        }
        let Some(execution) = state.zone_audio_hub.committed_execution() else {
            return false;
        };
        state
            .zone_audio_hub
            .confirmed_presentation_floor()
            .is_some_and(|boundary| boundary > execution.mapping.timeline_origin_zone_us)
            && state.source_preparation.finish_presented_seek(execution.execution_id)
    }

    pub(super) fn refresh_position_from_clock(state: &mut ZoneState) -> PlaybackSample {
        let sample = Self::sample_playback_clock(state);
        state.position.current_ms = sample.position.current_ms;
        sample
    }

    fn sample_playback_clock(state: &ZoneState) -> PlaybackSample {
        let mut position = state.position.clone();
        if let Some(execution) = Self::precise_presentation_execution(state) {
            return Self::sample_precise_position(execution, &state.audio_inputs, position, monotonic_usec());
        }
        if let Some(anchor) = state.position_anchor_started_at {
            position.current_ms = Self::clamp_position(
                position.total_ms,
                state
                    .position_anchor_ms
                    .saturating_add(anchor.elapsed().as_millis() as u64),
            );
        }
        PlaybackSample {
            position,
            ..Default::default()
        }
    }

    /// A committed Precise Playing execution needs both position advancement
    /// and periodic publication, regardless of which control rebuilt it.
    pub(super) fn start_precise_playback_progress(state: &mut ZoneState) {
        state.position_anchor_started_at = None;
        Self::refresh_position_from_clock(state);
        Self::start_playback_loop(state);
    }

    pub(super) fn precise_presentation_execution(state: &ZoneState) -> Option<&CommittedPreciseExecution> {
        (state.playback_state == PlaybackState::Playing)
            .then(|| state.zone_audio_hub.committed_execution())
            .flatten()
    }

    fn sample_precise_position(
        execution: &CommittedPreciseExecution,
        inputs: &super::audio_inputs::AudioInputs,
        mut position: PlaybackPosition,
        now_zone_us: i64,
    ) -> PlaybackSample {
        let mapping = &execution.mapping;
        let origin = mapping.timeline_origin_zone_us;
        let duration_limit = if position.total_ms == 0 {
            u64::MAX
        } else {
            position.total_ms
        };
        let (current_ms, file_wait) = inputs.cursor_at(now_zone_us).unwrap_or_else(|| {
            let at = mapping.position_ms(now_zone_us.max(origin), duration_limit);
            (at.unwrap_or(mapping.track_origin_position_ms), false)
        });
        position.current_ms = current_ms.min(duration_limit);
        PlaybackSample {
            position,
            file_wait,
            progress: Some(PrecisePlaybackProgress {
                execution_id: execution.execution_id,
                advancing: now_zone_us >= origin && !file_wait,
            }),
        }
    }

    pub(super) fn stop_position_clock(state: &mut ZoneState) {
        Self::refresh_position_from_clock(state);
        state.position_anchor_ms = state.position.current_ms;
        state.position_anchor_started_at = None;
    }

    pub(super) async fn enter_paused_state_with_emit(state: &mut ZoneState, pause_reason: Option<PauseReason>) {
        let previous_playback_state = state.playback_state;
        Self::set_position_snapshot(state, state.position.current_ms);
        state.playback_state = PlaybackState::Paused;
        state.pause_reason = pause_reason;
        if matches!(pause_reason, Some(PauseReason::SourceFailure | PauseReason::User)) {
            state.playback_intent = PlaybackState::Paused;
        }
        state.position.buffer_fill = 0.0;
        state.position_anchor_started_at = None;
        state.playback_loop.stop();

        Self::emit_player_state_snapshot(state, Some(PlaybackState::Paused)).await;
        Self::warn_if_output_loss_paused(state, previous_playback_state).await;
    }

    pub(super) async fn pause_due_to_missing_active_devices(
        state: &mut ZoneState,
        reason: PauseReason,
        control_authority_revision: u64,
    ) {
        if !matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering)
            || !state.active_devices.is_empty()
        {
            return;
        }

        let previous_playback_state = state.playback_state;
        state.zone_audio_hub.cancel_source_continuation();
        Self::stop_position_clock(state);
        state.playback_state = PlaybackState::Paused;
        state.pause_reason = Some(reason);
        if reason == PauseReason::User {
            state.playback_intent = PlaybackState::Paused;
        }
        state.playback_loop.stop();

        Self::record_player_control(state);
        Self::publish_shared_state(state);
        if let Some(emit_sender) = state.emit_sender.clone() {
            let player_state = Self::build_player_state_snapshot_for_revision(state, None, control_authority_revision);
            emit_sender.player_state_changed(player_state).await;
        }
        Self::warn_if_output_loss_paused(state, previous_playback_state).await;
    }

    pub(super) fn resolve_music_ids_from_list(music_list: &MusicList) -> Result<Vec<MusicId>> {
        let db = crate::db::AppDb::get();
        db.resolve_list_ids(music_list, |snapshot, content| {
            db.install_queue_snapshot(snapshot, content)
        })
    }

    pub(super) fn resolve_queue_runtime_order_from_working_order(
        music_list: &MusicList,
    ) -> Result<Option<(Vec<MusicId>, Option<Vec<PlayCursor>>)>> {
        if music_list.kind != ListKind::Queue {
            return Ok(None);
        }

        let (entries, _) = crate::db::AppDb::get().query_queue_working_order_tracks(&music_list.id, 0, u32::MAX)?;
        if entries.is_empty() {
            let working_order_meta = crate::db::AppDb::get().get_queue_working_order_meta(&music_list.id)?;
            let snapshot_count = crate::db::AppDb::get()
                .get_music_list(&music_list.id)?
                .map(|list| list.music_count.max(0) as u64)
                .unwrap_or(0);
            tracing::warn!(
                queue_id = %music_list.id,
                source_type = ?music_list.source_type,
                snapshot_count,
                current_epoch = working_order_meta.as_ref().map(|meta| meta.current_epoch),
                authority_revision = working_order_meta.as_ref().map(|meta| meta.authority_revision),
                baseline_revision = working_order_meta.as_ref().map(|meta| meta.baseline_revision),
                origin = ?working_order_meta.as_ref().map(|meta| meta.origin.clone()),
                current_base_kind = ?working_order_meta.as_ref().map(|meta| meta.current_base_kind),
                "resolve_queue_runtime_order_from_working_order returned no entries"
            );
            return Ok(None);
        }

        let music_ids = entries.iter().map(|entry| entry.music_id.clone()).collect();
        let play_cursors = entries
            .into_iter()
            .map(|entry| PlayCursor::ExplicitEntry {
                entry_id: entry.entry_id,
            })
            .collect();
        Ok(Some((music_ids, Some(play_cursors))))
    }

    pub(super) fn resolve_play_cursors_from_list(music_list: &MusicList) -> Result<Option<Vec<PlayCursor>>> {
        if music_list.kind != ListKind::Queue
            && !matches!(
                music_list.source_type,
                SourceType::Explicit
                    | SourceType::RemoteLibraryBrowseMirror
                    | SourceType::RemoteLibraryWorkspaceSnapshot
            )
        {
            return Ok(None);
        }

        crate::db::AppDb::get()
            .get_list_entry_ids(&music_list.id)
            .map(|entry_ids| {
                Some(
                    entry_ids
                        .into_iter()
                        .map(|entry_id| PlayCursor::ExplicitEntry { entry_id })
                        .collect(),
                )
            })
    }

    /// 启动播放循环（1s 间隔，仅用于位置同步和状态持久化）
    ///
    /// PlaybackTick 不以曲目时长推断播放完成。
    pub(super) fn start_playback_loop(state: &mut ZoneState) {
        let actor_ref = state.myself.clone();
        let scheduled_start = Self::precise_presentation_execution(state)
            .map(|execution| (execution.execution_id, execution.mapping.timeline_origin_zone_us));
        state.playback_loop.replace(tokio::spawn(async move {
            if let Some((execution_id, start_at_zone_us)) = scheduled_start {
                let until_start = start_at_zone_us.saturating_sub(monotonic_usec()).max(0) as u64;
                tokio::time::sleep(Duration::from_micros(until_start)).await;
                if actor_ref
                    .cast(ZoneMessage::PrecisePresentationStarted { execution_id })
                    .is_err()
                {
                    return;
                }
            }
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(1));

            loop {
                interval.tick().await;

                // 检查播放状态
                if let Ok(state) = call!(actor_ref, ZoneMessage::GetPlaybackState) {
                    if !matches!(state, PlaybackState::Playing | PlaybackState::Buffering) {
                        tracing::trace!("Playback state changed, stopping playback loop");
                        break;
                    }
                } else {
                    tracing::trace!("Playback loop: Zone actor stopped");
                    break;
                }

                // 发送播放循环 tick（位置同步 + 持久化）
                if actor_ref
                    .cast(ZoneMessage::PlaybackTick {
                        control_authority_revision: Zone::current_control_authority_revision(),
                    })
                    .is_err()
                {
                    tracing::trace!("Playback loop: Zone actor stopped");
                    break;
                }
            }

            tracing::trace!("Playback loop stopped");
        }));
    }

    pub(super) fn active_len(state: &ZoneState) -> usize {
        state.music_ids.len()
    }

    pub(super) fn active_baseline_index_at(state: &ZoneState, index: usize) -> Option<usize> {
        if index >= state.music_ids.len() {
            return None;
        }
        Some(index)
    }

    pub(super) fn active_shuffle_position_for_baseline_index(
        state: &ZoneState,
        baseline_index: usize,
    ) -> Option<usize> {
        if baseline_index >= state.music_ids.len() {
            return None;
        }
        Some(baseline_index)
    }

    pub(super) fn active_music_id_at(state: &ZoneState, index: usize) -> Option<MusicId> {
        let baseline_index = Self::active_baseline_index_at(state, index)?;
        state.music_ids.get(baseline_index).cloned()
    }

    pub(super) fn active_play_cursor_at(state: &ZoneState, index: usize) -> Option<PlayCursor> {
        let baseline_index = Self::active_baseline_index_at(state, index)?;
        state
            .play_cursors
            .as_ref()
            .and_then(|cursors| cursors.get(baseline_index).cloned())
    }

    pub(super) fn current_play_cursor(state: &ZoneState) -> Option<PlayCursor> {
        state
            .current_index
            .and_then(|idx| Self::active_play_cursor_at(state, idx))
    }

    /// Validate against the live cursor before changing any queue state. Refresh
    /// never owns transport intent, pending operations or audio resources.
    pub(super) fn refresh_queue_order(
        state: &mut ZoneState,
        music_list: MusicList,
        music_ids: Vec<MusicId>,
        play_cursors: Vec<PlayCursor>,
        order_mode: PlaybackOrderMode,
    ) -> Result<bool> {
        if state.music_list.as_ref().map(|list| &list.id) != Some(&music_list.id) {
            return Ok(false);
        }
        anyhow::ensure!(
            music_ids.len() == play_cursors.len(),
            "queue refresh cursor count mismatch"
        );
        let current_index = if let Some(cursor) = Self::current_play_cursor(state) {
            let index = play_cursors
                .iter()
                .position(|candidate| candidate == &cursor)
                .ok_or_else(|| anyhow::anyhow!("queue refresh is missing the current entry"))?;
            anyhow::ensure!(
                state
                    .current_index
                    .and_then(|index| Self::active_music_id_at(state, index))
                    .as_ref()
                    == music_ids.get(index),
                "queue refresh changed the current entry music"
            );
            Some(index)
        } else {
            anyhow::ensure!(
                state.current_index.is_none(),
                "queue refresh current cursor unavailable"
            );
            (!music_ids.is_empty()).then_some(0)
        };
        state.music_list = Some(music_list);
        state.music_ids = music_ids;
        state.play_cursors = Some(play_cursors);
        state.current_index = current_index;
        state.playback_order_mode = order_mode;
        Ok(true)
    }

    pub(super) fn should_preserve_loaded_track_on_music_list_reload(
        state: &ZoneState,
        incoming_list_id: &str,
        start_music_id: Option<&MusicId>,
        start_play_cursor: Option<&PlayCursor>,
    ) -> bool {
        if !matches!(
            state.playback_state,
            PlaybackState::Playing | PlaybackState::Paused | PlaybackState::Buffering
        ) {
            return false;
        }
        if state.zone_audio_hub.committed_execution().is_none() {
            return false;
        }
        // Metadata alone survives replacement retirement; the committed execution
        // above proves that this loaded selection is still current.
        if !state.audio_inputs.is_queue_background() || state.current_track.is_none() {
            return false;
        }
        if state.music_list.as_ref().map(|music_list| music_list.id.as_str()) != Some(incoming_list_id) {
            return false;
        }

        if let Some(play_cursor) = start_play_cursor {
            return Self::current_play_cursor(state).as_ref() == Some(play_cursor);
        }
        if let Some(music_id) = start_music_id {
            return state
                .current_index
                .and_then(|index| Self::active_music_id_at(state, index))
                .as_ref()
                == Some(music_id);
        }

        false
    }

    fn project_track_metadata(state: &ZoneState, mut snapshot: PlayerState) -> PlayerState {
        if let Some(music_id) = Self::playing_queue_music_id(state) {
            let selected = state
                .precise_source
                .as_ref()
                .filter(|_| state.precise_source_candidate == Self::current_queue_candidate(state));
            let actual = selected
                .and_then(|source| source.catalog_id())
                .filter(|id| *id != &music_id);
            let source_id = music_id.as_uuid();
            let music = crate::db::AppDb::get()
                .playback_music(&music_id, snapshot.play_cursor.as_ref(), None, actual)
                .ok()
                .flatten();
            snapshot = snapshot.with_music_id(music_id);
            snapshot.source_format = state.source_format_for(source_id);
            snapshot.host_file = selected.and_then(|source| source.host_file());
            if let Some(music) = music {
                snapshot = snapshot.with_music(&music.meta);
                // A restored queue can be paused before the decoder ever opens.
                // The requested item's catalog cannot describe an alternate file.
                if selected.is_none() && snapshot.source_format.is_none() && music.meta.quality.is_empty() {
                    let detail = &music.detail;
                    let codec = if detail.codec.is_empty() {
                        &detail.format
                    } else {
                        &detail.codec
                    };
                    snapshot.quality = Some(codec.to_ascii_uppercase());
                }
                return snapshot;
            }
        }
        if let Some(track) = &state.current_track {
            Self::apply_track_metadata_fallback(&mut snapshot, track);
        }
        snapshot
    }

    fn apply_track_metadata_fallback(player_state: &mut PlayerState, track: &TrackInfo) {
        if player_state.title.as_deref().is_none_or(str::is_empty) && !track.title.is_empty() {
            player_state.title = Some(track.title.clone());
        }
        if player_state.artist.as_deref().is_none_or(str::is_empty)
            && track.artist.as_deref().is_some_and(|artist| !artist.is_empty())
        {
            player_state.artist = track.artist.clone();
        }
        if player_state.album.as_deref().is_none_or(str::is_empty)
            && track.album.as_deref().is_some_and(|album| !album.is_empty())
        {
            player_state.album = track.album.clone();
        }
    }

    // Read the original command owner at each handoff; no parallel intent or
    // generation is needed. AutoNext and membership/recovery commands are not
    // explicit transport controls and retain the source-failure manual policy.
    pub(super) fn has_pending_precise_control(state: &ZoneState) -> bool {
        Self::pending_precise_operation(state).is_some_and(Self::replaces_ready_precise_operation)
    }

    fn pending_precise_operation(state: &ZoneState) -> Option<&ZoneMessage> {
        state
            .source_preparation
            .current
            .as_ref()
            .map(|pending| &pending.message)
            .or_else(|| {
                state
                    .ready_precise_operation
                    .as_ref()
                    .map(|ready| &ready.operation.successor)
            })
            .or_else(|| {
                state
                    .zone_audio_hub
                    .teardown_transaction()
                    .and_then(|transaction| transaction.pending_operation.as_ref())
                    .map(|operation| &operation.successor)
            })
    }

    /// Source policy consumes the original presentation/retirement facts. It
    /// never supplies ACKs or gives an abnormal source AutoNext permission.
    pub(super) async fn settle_failed_precise_source(
        state: &mut ZoneState,
        track_id: uuid::Uuid,
        failure: lianyin_share::structs::request::PlaybackSourceFailure,
    ) -> bool {
        if Self::has_pending_precise_control(state) {
            // The accepted command still owns preparation/retirement. Retain
            // failure truth in the Hub, but do not cancel its successor or ACKs.
            return true;
        }
        let unproven = state.zone_audio_hub.finished_track_unproven_participants(track_id);
        if state.zone_audio_hub.unfenced_participant_count() > 0
            && !state.zone_audio_hub.source_failure_drained(track_id)
            && unproven.is_empty()
        {
            return false;
        }
        Self::record_source_failure(state, None, failure);
        state.zone_audio_hub.cancel_source_continuation();
        state.playback_intent = PlaybackState::Paused;
        state.pause_reason = Some(PauseReason::SourceFailure);
        state.is_transitioning = false;
        Self::discard_ready_precise_operation(state);
        if state.zone_audio_hub.owned_execution().is_some() {
            let _ = Self::begin_precise_teardown_with_successor(
                state,
                crate::music_player::types::PreciseTeardownReason::Pause,
                ZoneMessage::Pause,
            );
            if let Some(transaction) = state.zone_audio_hub.teardown_transaction_mut() {
                transaction.unproven.extend(unproven);
            }
        } else {
            Self::stop_position_clock(state);
            state.playback_loop.stop();
            state.playback_state = PlaybackState::Paused;
        }
        Self::emit_player_state_snapshot(state, None).await;
        true
    }

    pub(super) fn record_source_failure(
        state: &mut ZoneState,
        device_id: Option<&str>,
        failure: lianyin_share::structs::request::PlaybackSourceFailure,
    ) -> uuid::Uuid {
        use lianyin_share::structs::player_state::{SourceFailureNotice, SourceFailureNoticeScope};
        let scope = device_id.map_or(SourceFailureNoticeScope::CommonSource, |device_id| {
            SourceFailureNoticeScope::Target {
                device_id: device_id.to_owned(),
            }
        });
        if let Some(notice) = state
            .source_failures
            .notices
            .iter()
            .find(|notice| notice.scope == scope && notice.failure == failure)
        {
            return notice.notice_id;
        }
        state.source_failures.notices.retain(|notice| notice.scope != scope);
        let notice_id = uuid::Uuid::now_v7();
        tracing::warn!(
            %notice_id,
            source_stage = ?failure.stage,
            source_scope = ?failure.scope,
            source_cause = ?failure.cause,

            target_scoped = device_id.is_some(),
            "playback owner recorded source failure"
        );
        state.source_failures.notices.push(SourceFailureNotice {
            notice_id,
            scope,
            failure,
        });
        notice_id
    }

    pub(super) fn report_source_preparation_failure(
        state: &mut ZoneState,
        device_id: Option<&str>,
        failure: lianyin_share::structs::request::PlaybackSourceFailure,
    ) -> PreciseCommitError {
        let notice_id = Self::record_source_failure(state, device_id, failure);
        PreciseCommitError::SourceFailureReported(lianyin_share::structs::invoke::PlaybackSourceFailureReported {
            notice_id,
            failure,
        })
    }

    /// Read the same pending command that will own the next execution. Cleanup
    /// without a successor is not a request to resume playback.
    pub(super) fn playback_control_projection(state: &ZoneState) -> PlaybackControlProjection {
        if Self::selected_track_is_waiting(state) {
            return PlaybackControlProjection {
                next_action: PlaybackControlAction::Pause,
                waiting_for_playback: true,
            };
        }
        let pending = Self::pending_precise_operation(state);
        // Supply replacement owns the user intent; its retirement Pause is only an
        // internal cleanup successor, not a user request to stop the handoff.
        let wants_playback = if state.audio_inputs.has_held_background() {
            false
        } else if state.source_preparation.replacement.is_some() {
            state.playback_intent == PlaybackState::Playing
        } else {
            match pending {
                Some(
                    ZoneMessage::Play
                    | ZoneMessage::PlayAuthorized { .. }
                    | ZoneMessage::LoadMusicList { .. }
                    | ZoneMessage::LoadMusicListAuthorized { .. },
                ) => true,
                Some(
                    ZoneMessage::Pause
                    | ZoneMessage::Stop
                    | ZoneMessage::PrepareDelete { .. }
                    | ZoneMessage::CompletePreciseFailureCleanup { recoverable: false, .. },
                ) => false,
                Some(_) => state.playback_intent == PlaybackState::Playing,
                None => {
                    state.playback_intent == PlaybackState::Playing
                        && (matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering)
                            || state.precise_playback_admission.is_some())
                }
            }
        };
        PlaybackControlProjection {
            next_action: if wants_playback {
                PlaybackControlAction::Pause
            } else {
                PlaybackControlAction::Play
            },
            waiting_for_playback: wants_playback && state.playback_state != PlaybackState::Playing,
        }
    }

    pub(super) async fn refresh_current_music_metadata(
        state: &mut ZoneState,
        update: &lianyin_share::structs::emit::MusicMetadataUpdatedMsg,
    ) -> bool {
        if !state.audio_inputs.is_queue_background() {
            return false;
        }
        let Some(requested) = state
            .current_index
            .and_then(|index| state.music_ids.get(index))
            .cloned()
        else {
            return false;
        };
        // A notification can arrive after a selection or another identity
        // change. Resolve the current raw entry now; never apply its old target.
        let music = match crate::db::AppDb::get().playback_music(
            &requested,
            Self::current_play_cursor(state).as_ref(),
            None,
            None,
        ) {
            Ok(music) => music,
            Err(error) => {
                tracing::warn!(%error, "读取当前播放资料失败");
                return false;
            }
        };
        let Some(music) = music else { return false };
        if !update.affects(&requested) && !update.affects(&music.meta.id) {
            return false;
        }
        state.lyrics_revision = state.lyrics_revision.saturating_add(1);
        if let Some(track) = state.current_track.as_mut() {
            track.title = music.meta.title;
            track.artist = (!music.meta.artist.is_empty()).then_some(music.meta.artist);
            track.album = (!music.meta.album.is_empty()).then_some(music.meta.album);
        }
        Self::emit_player_state_snapshot(state, None).await;
        true
    }

    pub(super) fn build_player_state_snapshot(
        state: &mut ZoneState,
        playback_state_override: Option<PlaybackState>,
    ) -> PlayerState {
        Self::build_player_state_snapshot_for_revision(
            state,
            playback_state_override,
            Self::current_control_authority_revision(),
        )
    }

    pub(super) fn build_player_state_snapshot_for_revision(
        state: &mut ZoneState,
        playback_state_override: Option<PlaybackState>,
        control_authority_revision: u64,
    ) -> PlayerState {
        if state.playback_state == PlaybackState::Playing {
            Self::refresh_position_from_clock(state);
        }

        state.source_failures.notices.retain(|notice| match &notice.scope {
            lianyin_share::structs::player_state::SourceFailureNoticeScope::CommonSource => true,
            lianyin_share::structs::player_state::SourceFailureNoticeScope::Target { device_id } => {
                state.device_ids.contains(device_id)
            }
        });
        let active_queue_id = state.music_list.as_ref().map(|list| list.id.as_str());
        if state
            .accepted_order_projection
            .as_ref()
            .is_some_and(|projection| Some(projection.queue_id.as_str()) != active_queue_id)
        {
            state.accepted_order_projection = None;
        }
        Self::project_player_state_snapshot(state, playback_state_override, control_authority_revision)
    }

    /// Read-only projection shared by GUI publication and remote observers.
    pub(super) fn project_player_state_snapshot(
        state: &ZoneState,
        playback_state_override: Option<PlaybackState>,
        control_authority_revision: u64,
    ) -> PlayerState {
        let playback_state = state
            .audio_inputs
            .background_state(playback_state_override.unwrap_or(state.playback_state));
        let sample = if playback_state == PlaybackState::Playing {
            Self::sample_playback_clock(state)
        } else {
            PlaybackSample {
                position: state.position.clone(),
                ..Default::default()
            }
        }
        .for_display(state);
        let mut control = Self::playback_control_projection(state);
        let playback_state = if sample.file_wait && control.next_action == PlaybackControlAction::Pause {
            control.waiting_for_playback = true;
            PlaybackState::Buffering
        } else {
            playback_state
        };
        let mut player_state = PlayerState::new()
            .with_zone_id(state.zone_id.clone())
            .with_control_authority_revision(control_authority_revision)
            .with_playback_state(playback_state)
            .with_playback_control(control)
            .with_loop_mode(state.loop_mode)
            .with_playback_order_mode(state.playback_order_mode)
            .with_playback_position(sample.position)
            .with_volume(state.volume);
        player_state.precise_progress = sample.progress;
        player_state.playback_input_id = Some(state.source_preparation.latest_input_id);
        player_state.playback_entry_revision = Some(state.source_preparation.entry_revision);
        player_state.lyrics_revision = Some(state.lyrics_revision);
        let mut source_failure = state.source_failures.clone();
        source_failure.notices.retain(|notice| match &notice.scope {
            lianyin_share::structs::player_state::SourceFailureNoticeScope::CommonSource => true,
            lianyin_share::structs::player_state::SourceFailureNoticeScope::Target { device_id } => {
                state.device_ids.contains(device_id)
            }
        });
        player_state.source_failure = Some(source_failure);
        player_state.playback_source = Some(Self::playback_source_projection(state));

        if let Some(music_list_id) = state.music_list.as_ref().map(|music_list| music_list.id.clone()) {
            player_state = player_state.with_music_list_id(music_list_id);
        }

        if state.audio_inputs.is_queue_background() {
            if let Some(play_cursor) = Self::current_play_cursor(state) {
                player_state = player_state.with_play_cursor(play_cursor);
            }
        }

        player_state = Self::project_track_metadata(state, player_state);

        if let Some(projection) = state
            .accepted_order_projection
            .as_ref()
            .filter(|projection| Some(&projection.queue_id) == player_state.music_list_id.as_ref())
        {
            player_state.active_working_order = projection.active_working_order.clone();
            if let Some(mut queue_state) = projection.active_queue_playback_state.clone() {
                queue_state.order_mode = state.playback_order_mode;
                queue_state.last_entry_id = None;
                queue_state.current_entry_id = match player_state.play_cursor.as_ref() {
                    Some(PlayCursor::ExplicitEntry { entry_id }) => Some(entry_id.clone()),
                    _ => None,
                };
                player_state.active_queue_playback_state = Some(queue_state);
            }
        }

        state.audio_inputs.project_track(&mut player_state);
        Self::project_selected_track_request(state, &mut player_state);
        player_state
    }

    pub(super) fn record_player_control(state: &mut ZoneState) {
        if let Some(program) = &mut state.audio_inputs.live_program {
            program.mark_unchanged();
        }
        use crate::music_player::quality::{self, ControlState, QualityEvent};
        let control = ControlState {
            execution_id: state.zone_audio_hub.committed_execution().map(|e| e.execution_id),
            playback: state.playback_state,
            intent: state.playback_intent,
            user_pause: state.pause_reason == Some(PauseReason::User),
        };
        if state.zone_audio_hub.last_quality_control != Some(control) {
            state.zone_audio_hub.last_quality_control = Some(control);
            quality::record(
                QualityEvent::Control {
                    zone_id: state.zone_id.to_string(),
                    lifetime: state.zone_lifetime_id,
                    state: control,
                },
                false,
            );
        }
    }

    pub(super) async fn emit_player_state_snapshot(
        state: &mut ZoneState,
        playback_state_override: Option<PlaybackState>,
    ) {
        Self::record_player_control(state);
        Self::publish_shared_state(state);
        let Some(control_authority_revision) = Self::current_authority_revision_for_player_publication(state) else {
            return;
        };
        let player_state =
            Self::build_player_state_snapshot_for_revision(state, playback_state_override, control_authority_revision);
        // A full update between ticks may already have shown a wait to the local controls.
        state.audio_inputs.reported_file_wait = state.playback_state == PlaybackState::Playing
            && player_state.playback_state == Some(PlaybackState::Buffering);
        if let Some(emit_sender) = &state.emit_sender {
            emit_sender.player_state_changed(player_state).await;
        }
    }

    pub(super) fn persisted_playback_state(state: &ZoneState) -> PlaybackState {
        match state.audio_inputs.background_state(state.playback_state) {
            PlaybackState::Buffering => match state.playback_intent {
                PlaybackState::Playing => PlaybackState::Playing,
                PlaybackState::Paused => PlaybackState::Paused,
                PlaybackState::Stopped => PlaybackState::Stopped,
                PlaybackState::Error | PlaybackState::Buffering | PlaybackState::Pausing => PlaybackState::Paused,
            },
            PlaybackState::Pausing => match state.playback_intent {
                PlaybackState::Stopped => PlaybackState::Stopped,
                _ => PlaybackState::Paused,
            },
            playback_state => playback_state,
        }
    }

    pub(super) fn persisted_playback_position(
        state: &ZoneState,
    ) -> lianyin_share::structs::player_state::PlaybackPosition {
        state.position.clone()
    }

    pub(super) async fn maybe_save_playback_state_on_tick(state: &mut ZoneState, reason: &'static str) -> bool {
        if state.audio_inputs.has_held_background() {
            return false;
        }
        if state.is_transitioning {
            tracing::debug!(
                zone = %state.name,
                reason,
                playback_state = ?state.playback_state,
                current_ms = state.position.current_ms,


                "Skip tick playback state save while transitioning"
            );
            return false;
        }
        if !matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering) {
            tracing::debug!(
                zone = %state.name,
                reason,
                playback_state = ?state.playback_state,
                current_ms = state.position.current_ms,


                "Skip tick playback state save for inactive state"
            );
            return false;
        }
        if state.last_save_time.elapsed() < Duration::from_secs(1) {
            tracing::debug!(
                zone = %state.name,
                reason,
                playback_state = ?state.playback_state,
                current_ms = state.position.current_ms,


                "Skip tick playback state save before interval"
            );
            return false;
        }

        state.last_save_time = Instant::now();
        let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
        Self::save_playback_state(state, current_music_id).await;
        true
    }

    /// 保存当前播放状态到数据库（用于程序重启后恢复）
    pub(super) async fn save_playback_state(state: &ZoneState, _music_id: Option<MusicId>) {
        use lianyin_share::structs::player_state::ZoneConfig;

        if super::startup_persistence_aborted(state) {
            tracing::debug!(zone_id = %state.zone_id, "Skip startup-attempt playback persistence after abort");
            return;
        }
        if state.suppress_persist_on_stop {
            tracing::debug!(zone = %state.name, zone_id = %state.zone_id, "Skip saving playback state for deleting zone");
            return;
        }

        // 获取现有的 ZoneConfig 并更新
        let current_config = crate::db::AppDb::get()
            .get_zone_config(state.zone_id.clone())
            .ok()
            .flatten();
        let play_cursor = Self::current_play_cursor(state);
        let persisted_playback_state = if state.audio_inputs.is_queue_background() {
            Self::persisted_playback_state(state)
        } else {
            PlaybackState::Paused
        };
        let persisted_playback_position = if state.audio_inputs.is_queue_background() {
            Self::persisted_playback_position(state)
        } else {
            state
                .audio_inputs
                .retained_queue_position
                .clone()
                .or_else(|| {
                    current_config
                        .as_ref()
                        .and_then(|config| config.playback_position.clone())
                })
                .unwrap_or_default()
        };
        let config = if let Some(mut config) = current_config {
            config.transport_preference = state.transport_preference;
            config.source_preference = state.source_preference;
            config.mixing = state.audio_inputs.settings;
            config.loop_mode = state.loop_mode;
            config.playback_state = persisted_playback_state;
            config.playback_position = Some(persisted_playback_position);
            config.volume = state.volume;
            config.play_cursor = play_cursor.clone();
            config
        } else {
            ZoneConfig {
                output_levels: Default::default(),
                output_channels: Default::default(),
                output_device_names: Default::default(),
                id: state.zone_id.clone(),
                name: state.name.clone(),
                device_ids: state.device_ids.clone(),
                remote_device_relations: vec![],
                collaboration: Default::default(),
                transport_preference: state.transport_preference,
                source_preference: state.source_preference,
                mixing: state.audio_inputs.settings,
                volume: state.volume,
                loop_mode: state.loop_mode,
                playback_position: Some(persisted_playback_position),
                playback_state: persisted_playback_state,
                play_cursor: play_cursor.clone(),
                workspace_state: None,
                sort_order: 0,
                manual_delay_ms: 0.0,
            }
        };

        if let Some(music_list) = state
            .music_list
            .as_ref()
            .filter(|music_list| music_list.kind == ListKind::Queue)
            && let Ok(Some(mut queue_playback_state)) = crate::db::AppDb::get().get_queue_playback_state(&music_list.id)
        {
            let current_entry_id = match play_cursor.as_ref() {
                Some(PlayCursor::ExplicitEntry { entry_id }) => Some(entry_id.clone()),
                _ => None,
            };
            if queue_playback_state.current_entry_id != current_entry_id {
                queue_playback_state.last_entry_id = queue_playback_state.current_entry_id.clone();
            }
            queue_playback_state.current_entry_id = current_entry_id;
            queue_playback_state.order_mode = state.playback_order_mode;
            if let Err(error) = crate::db::AppDb::get().upsert_queue_playback_state(&queue_playback_state) {
                tracing::error!(zone = %state.name, error = %error, "Failed to save queue playback state");
            }
        }

        if let Err(e) = crate::db::AppDb::get().save_zone_runtime_config(config) {
            tracing::error!(zone = %state.name, error = %e, "Failed to save playback state");
        }
    }

    pub(super) fn clear_loaded_music_list(state: &mut ZoneState, clear_music_list: bool) {
        if clear_music_list {
            state.music_list = None;
        }
        state.music_ids.clear();
        state.play_cursors = None;
        state.current_index = None;
        state.current_track = None;
        state.playback_state = PlaybackState::Stopped;
        state.playback_intent = PlaybackState::Stopped;
        state.position.total_ms = 0;
        Self::set_position_snapshot(state, 0);
        state.position_anchor_started_at = None;

        state.playback_loop.stop();
        state.is_transitioning = false;
    }

    pub(super) fn remove_queue_entry_from_runtime(
        state: &mut ZoneState,
        playlist_id: &str,
        entry_id: &MusicListEntryId,
    ) -> QueueEntryRemoval {
        let Some(music_list) = state.music_list.as_ref() else {
            return QueueEntryRemoval::Unchanged;
        };
        if music_list.id != playlist_id {
            return QueueEntryRemoval::Unchanged;
        }

        let target_cursor = PlayCursor::ExplicitEntry {
            entry_id: entry_id.clone(),
        };
        let Some(play_cursors) = state.play_cursors.as_ref() else {
            return QueueEntryRemoval::Unchanged;
        };
        let Some(original_index) = play_cursors.iter().position(|cursor| *cursor == target_cursor) else {
            return QueueEntryRemoval::Unchanged;
        };

        let current_cursor = Self::current_play_cursor(state);
        let active_removed_index = state
            .play_cursors
            .as_ref()
            .and_then(|cursors| cursors.iter().position(|cursor| *cursor == target_cursor))
            .and_then(|baseline_index| Self::active_shuffle_position_for_baseline_index(state, baseline_index));
        let was_current = current_cursor.as_ref().is_some_and(|cursor| *cursor == target_cursor);
        let replacement_cursor = if was_current {
            let removed_index = active_removed_index.unwrap_or_else(|| state.current_index.unwrap_or(0));
            let mut remaining_active_cursors = (0..Self::active_len(state))
                .filter_map(|index| Self::active_play_cursor_at(state, index))
                .collect::<Vec<_>>();
            if removed_index < remaining_active_cursors.len() {
                remaining_active_cursors.remove(removed_index);
            }
            remaining_active_cursors
                .get(removed_index.min(remaining_active_cursors.len().saturating_sub(1)))
                .cloned()
        } else {
            current_cursor.clone()
        };

        state.music_ids.remove(original_index);
        if let Some(play_cursors) = state.play_cursors.as_mut() {
            play_cursors.remove(original_index);
        }

        let active_len_after = Self::active_len(state);
        if active_len_after == 0 {
            Self::clear_deleted_queue_selection(state, false);
            return QueueEntryRemoval::Cleared;
        }

        state.current_index = replacement_cursor.as_ref().and_then(|cursor| {
            state
                .play_cursors
                .as_ref()
                .and_then(|cursors| cursors.iter().position(|candidate| candidate == cursor))
        });

        if was_current {
            return QueueEntryRemoval::ReloadCurrent;
        }

        QueueEntryRemoval::Updated
    }

    /// Prepare the next media execution after retiring the old one.
    pub(super) async fn seek_rebuild_for_precise_sync(
        state: &mut ZoneState,
        position_ms: u64,
        precise_operation_grant: PreciseOperationGrant,
        seek_outputs: super::seek_output::SeekOutputs,
    ) -> Result<(), PreciseCommitError> {
        if state.zone_audio_hub.owned_execution().is_some() {
            tracing::error!(zone = %state.name, "Precise seek replacement bypassed the committed teardown barrier");
            return Err(PreciseCommitError::StaleExecution);
        }

        Self::reopen_queue_timeline(
            state,
            position_ms,
            precise_operation_grant,
            PreciseOperationKind::Seek,
            seek_outputs,
        )
        .await
    }
}

#[cfg(test)]
mod source_outcome_tests {
    use super::*;

    #[test]
    fn precise_position_stays_at_seek_origin_until_presentation_boundary() {
        let execution = CommittedPreciseExecution {
            execution_id: uuid::Uuid::from_u128(1),
            stream_id: uuid::Uuid::from_u128(2),
            generation: 1,
            authority_revision: 1,
            participants: Vec::new(),
            mapping: lianyin_share::structs::request::PreciseExecutionMapping {
                track_origin_position_ms: 4_000,
                timeline_origin_zone_us: 2_000_000,
                transport_sample_rate_hz: 48_000,
            },
            continuation_proof: None,
        };
        let inputs = Default::default();
        let sample = |now| {
            Zone::sample_precise_position(
                &execution,
                &inputs,
                PlaybackPosition {
                    total_ms: 10_000,
                    ..Default::default()
                },
                now,
            )
        };
        let before = sample(1_999_999);
        let start = sample(2_000_000);
        let after = sample(2_250_000);
        assert_eq!(
            (
                before.position.current_ms,
                start.position.current_ms,
                after.position.current_ms
            ),
            (4_000, 4_000, 4_250)
        );
        assert!(!before.file_wait && !before.progress.unwrap().advancing && start.progress.unwrap().advancing);
    }
}
