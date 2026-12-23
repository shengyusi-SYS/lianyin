//! Keeps a retired device stream on its original pipeline until a Seek claims it.

use super::*;
use crate::music_player::sendspin_adapter::pcm::{Gate0AudioPath, RetainedDeviceAudio};
use crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant;
use crate::music_player::sync::queue_depth::PRECISE_START_SAFETY_MARGIN_MS;
use crate::music_player::types::{PreciseOutputFacts, PreciseOutputFinalization};

pub(super) struct RetainedSeekOutput {
    pub(super) result: PreciseOutputFinalization,
    pub(super) facts: Arc<PreciseOutputFacts>,
    previous: RendererOutputScope,
    stream: RetainedDeviceAudio,
}

pub(super) struct ReboundSeekOutput {
    pub(super) path: Gate0AudioPath,
    pub(super) deadline: PreciseLifecycleInstant,
    pub(super) execution_id: uuid::Uuid,
    pub(super) callback: Option<sendspin::audio::CallbackWindow>,
}

impl RetainedSeekOutput {
    pub(super) fn execution(&self) -> StreamExecutionTuple {
        execution_tuple(self.result.scope)
    }

    pub(super) fn release(&mut self) -> Result<()> {
        self.stream.release().context("release retained seek output")
    }

    fn matches_successor(&self, execution_id: Option<uuid::Uuid>, scope: &RendererOutputScope) -> bool {
        execution_id == Some(self.result.scope.execution_id) && scope.is_seek_successor_of(&self.previous)
    }
}

pub(super) fn execution_tuple(scope: ExecutionLivenessScope) -> StreamExecutionTuple {
    StreamExecutionTuple::new(scope.stream_id, scope.generation, scope.participant_epoch)
}

impl LocalDevice {
    pub(super) fn transfer_seek_file_session(
        state: &mut LocalDeviceState,
        successor: &SessionId,
        scope: &RendererOutputScope,
        previous_execution: uuid::Uuid,
    ) {
        if state.file_sessions.contains_key(successor) {
            return;
        }
        let previous = state.pipelines.iter().find_map(|(session_id, pipeline)| {
            let retained = pipeline.retained_seek_output.as_ref()?;
            retained
                .matches_successor(Some(previous_execution), scope)
                .then_some(session_id)
        });
        if let Some(session) = previous.and_then(|id| state.file_sessions.remove(id)) {
            // The old output can still receive a final cleanup after this transfer.
            // Only the successor owns the decoder from here on.
            state.file_sessions.insert(successor.clone(), session);
        }
    }

    pub(super) async fn retire_seek_output(
        state: &mut LocalDeviceState,
        session_id: &SessionId,
        scope: ExecutionLivenessScope,
    ) -> Result<Option<PreciseOutputFinalization>> {
        let Some(pipeline) = state.pipelines.get(session_id) else {
            return Ok(None);
        };
        let now = state.lifecycle_clock.now();
        let Some(grant) = pipeline
            .execution_liveness
            .as_ref()
            .filter(|grant| grant.scope() == scope && grant.is_alive(now))
        else {
            return Ok(None);
        };
        if let Some(retained) = &pipeline.retained_seek_output {
            return Ok((retained.result.scope == scope
                && retained.stream.is_open()
                && pipeline.cleanup_binding().is_none())
            .then_some(retained.result.clone()));
        }
        let Some(previous) = pipeline.data.output_scope.clone() else {
            return Ok(None);
        };
        let Some(runtime) = pipeline.data.attached_pcm_runtime.clone() else {
            return Ok(None);
        };
        let Some((_, mapping)) = runtime
            .installed_execution()
            .filter(|(installed, _)| *installed == scope)
        else {
            return Ok(None);
        };
        if pipeline.current_binding() != Some(execution_tuple(scope))
            || pipeline.cleanup_binding().is_some()
            || !runtime.is_active()
            || runtime.output_failure().is_some()
        {
            return Ok(None);
        }
        let expires = grant.deadline();
        Self::stop_precise_pipeline_feeder(state, session_id).await;
        let remaining_ms = expires
            .as_millis()
            .saturating_sub(state.lifecycle_clock.now().as_millis());
        let started_at = std::time::Instant::now();
        let deadline = started_at + Duration::from_millis(remaining_ms.min(PRECISE_START_SAFETY_MARGIN_MS));
        // Retirement waits for the device callback to return its old consumer.
        // Keep that wait off the runtime workers which drive the other outputs.
        let (boundary_us, stream) = tokio::task::spawn_blocking({
            let runtime = Arc::clone(&runtime);
            move || runtime.retire_for_seek(deadline)
        })
        .await
        .context("join the device's media retirement")??;
        let Some(stream) = stream else {
            tracing::debug!(
                execution_id = %scope.execution_id,
                elapsed = ?started_at.elapsed(),
                "Media retirement closed the device stream"
            );
            return Ok(None);
        };
        let facts = runtime
            .attach_receipt()
            .facts
            .expect("an installed output has execution facts");
        let result = PreciseOutputFinalization {
            rendered_media: runtime.rendered_media(),
            scope,
            failure: runtime.output_termination(scope).map(|fact| fact.failure),
            boundary_zone_us: mapping.project_media_boundary(boundary_us),
        };
        Self::clear_precise_pipeline(state, session_id, |_| Ok(()))?;
        let pipeline = state
            .pipelines
            .get_mut(session_id)
            .context("retired output lost its pipeline")?;
        pipeline.retiring_precise_output = None;
        pipeline.retained_seek_output = Some(RetainedSeekOutput {
            result: result.clone(),
            facts,
            previous,
            stream,
        });
        let cleared = state.cleared_generations.entry(session_id.clone()).or_default();
        cleared.retirement.retire(execution_tuple(scope), false);
        // The original grant and watchdog still own the exact old pipeline.
        Ok((state.lifecycle_clock.now() < expires && result.failure.is_none()).then_some(result))
    }

    pub(super) async fn rebind_seek_output(
        state: &mut LocalDeviceState,
        scope: &RendererOutputScope,
        reuse_output_from: Option<uuid::Uuid>,
        rebind: impl FnOnce(
            &mut RetainedDeviceAudio,
        ) -> Result<
            Option<Gate0AudioPath>,
            crate::music_player::sendspin_adapter::pcm::Gate0OutputEstablishmentFailure,
        >,
    ) -> Result<Option<ReboundSeekOutput>, PreciseAttachError> {
        let session_id = scope.session_id();
        let retained_session = state.pipelines.iter().find_map(|(id, pipeline)| {
            let retained = pipeline.retained_seek_output.as_ref()?;
            // A new attachment on the same remote session also owns replacing
            // any incompatible retired output before opening a stream.
            (id == &session_id || retained.matches_successor(reuse_output_from, scope)).then(|| id.clone())
        });
        let Some(old_id) = retained_session else {
            return Ok(None);
        };
        let now = state.lifecycle_clock.now();
        let deadline = state.pipelines.get(&old_id).and_then(|pipeline| {
            let retained = pipeline.retained_seek_output.as_ref()?;
            if !retained.stream.is_open()
                || !retained.matches_successor(reuse_output_from, scope)
                || pipeline.cleanup_binding().is_some()
            {
                return None;
            }
            pipeline
                .execution_liveness
                .as_ref()
                .filter(|grant| grant.is_alive(now))
                .map(ExecutionLivenessGrant::deadline)
        });
        let mut result = Ok(None);
        let mut transferred = false;
        if let Some(deadline) = deadline
            // Attach validated the new reservation before attempting the claim.
            && Self::release_pipeline_output_slot(state, &old_id).await.is_ok()
            && state.lifecycle_clock.now() < deadline
        {
            let retained = state
                .pipelines
                .get_mut(&old_id)
                .and_then(|pipeline| pipeline.retained_seek_output.as_mut())
                .expect("claim owns the retained pipeline");
            let callback = retained.stream.callback_window();
            let execution_id = retained.result.scope.execution_id;
            result = rebind(&mut retained.stream).map(|path| {
                path.map(|path| ReboundSeekOutput {
                    path,
                    deadline,
                    execution_id,
                    callback,
                })
            });
            transferred = retained.stream.was_transferred();
        }
        if !transferred {
            Self::finalize_precise_output(state, &old_id).await.map_err(|error| {
                tracing::warn!(%error, "retained output must close before a replacement can open");
                PreciseAttachError::OutputRoute(OutputRouteFailureReason::TeardownUnproven)
            })?;
        }
        Self::remove_precise_pipeline(state, &old_id);
        result.map_err(|error| {
            tracing::warn!(%error, "retained output rebind failed");
            PreciseAttachError::OutputRoute(error.reason())
        })
    }

    pub(super) fn remove_precise_pipeline(state: &mut LocalDeviceState, session_id: &SessionId) {
        state.pipelines.remove(session_id);
        if session_id.is_scoped_local_precise() {
            state.file_sessions.remove(session_id);
        }
    }

    pub(super) fn schedule_seek_output_expiry(
        myself: &ActorRef<LocalDeviceMessage>,
        pipeline: &mut PerSessionPipeline,
        lifecycle_clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
        execution: StreamExecutionTuple,
        at: PreciseLifecycleInstant,
    ) {
        if let Some(previous) = pipeline.execution_liveness_watchdog.take() {
            previous.abort();
        }
        let myself = myself.clone();
        let session_id = pipeline.session_id.clone();
        pipeline.execution_liveness_watchdog = Some(tokio::spawn(async move {
            lifecycle_clock.wait_until(at).await;
            let _ = myself.cast(LocalDeviceMessage::RetainedSeekOutputExpired { session_id, execution });
        }));
    }
}
