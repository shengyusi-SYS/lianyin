use std::collections::HashMap;

use super::*;
use crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant;
use crate::music_player::types::{ExecutionLivenessScope, PipelineData, PreciseExecutionMapping, SessionId};
use lianyin_share::structs::request::ExecutionLivenessAck;

/// LocalDevice 启动参数
pub struct LocalDeviceArguments {
    pub(crate) file_feeds: super::FileFeedExecutor,
    /// 设备 ID（用于日志和识别）
    pub device_id: DeviceId,
    /// 当前 actor 实例标识。
    pub actor_instance_id: u64,
    /// DeviceManager 已枚举并显式选定的 cpal 输出设备。
    pub cpal_device: cpal::Device,
    /// Shared lease authority for every stream targeting this physical output.
    #[cfg(feature = "sync-kernel")]
    pub output_route: super::output_slot::SharedOutputRoute,
    /// 设备路由与输出保留的管理者
    pub device_manager: Option<ActorRef<DeviceManagerMessage>>,
    pub lifecycle_clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
}

/// 单条 pipeline 的完整执行状态。
pub struct PerSessionPipeline {
    pub(super) file: Option<super::file_supply::OutputFile>,
    pub session_id: SessionId,
    pub device_id: DeviceId,
    pub data: PipelineData,

    /// Original renderer and mapping retained while exact output-slot cleanup retries.
    pub(super) retiring_precise_output: Option<(
        ExecutionLivenessScope,
        PreciseExecutionMapping,
        Arc<AttachedPcmStreamRuntime>,
    )>,
    pub(super) retained_seek_output: Option<super::seek_output::RetainedSeekOutput>,
    /// The previous execution's absolute deadline until the first new renewal.
    pub(super) seek_output_deadline: Option<crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant>,

    // 共享字段（两种模式都使用）
    pub execution_liveness: Option<ExecutionLivenessGrant>,
    pub execution_liveness_watchdog: Option<tokio::task::JoinHandle<()>>,
}

impl PerSessionPipeline {
    pub(crate) fn output_termination(
        &self,
        scope: ExecutionLivenessScope,
    ) -> Option<lianyin_share::structs::request::PreciseOutputTermination> {
        if let PipelineData {
            attached_pcm_runtime: Some(runtime),
            ..
        } = &self.data
            && let Some(fact) = runtime.output_termination(scope)
        {
            return Some(fact);
        }
        self.retiring_precise_output
            .as_ref()
            .filter(|(original, _, _)| *original == scope)
            .and_then(|(_, _, runtime)| runtime.output_termination(scope))
    }

    /// Only an exact, still-live binding can change its budget or extend its lease.
    pub(super) fn renew_execution(
        &mut self,
        scope: ExecutionLivenessScope,
        now: PreciseLifecycleInstant,
        budget: Option<OutputPlaybackBudget>,
    ) -> Option<RenewZoneExecutionLivenessResponse> {
        if self.current_binding() != Some(scope.stream())
            || self.cleanup_binding().is_some()
            || self.seek_output_deadline.is_some_and(|deadline| now >= deadline)
            || self
                .execution_liveness
                .as_ref()
                .is_some_and(|grant| grant.scope() != scope || !grant.is_alive(now))
        {
            return None;
        }
        let runtime = self.data.attached_pcm_runtime.as_ref()?;
        let (installed, mapping) = runtime.installed_execution()?;
        if installed != scope {
            return None;
        }
        let boundary_zone_us = mapping.project_media_boundary(runtime.execution_media_boundary(&mapping).ok()?)?;
        let (feedback, pending) = runtime.observe_output(budget);
        let due = pending.filter(|_| {
            runtime
                .output_zone_now_us()
                .is_some_and(|time| time >= boundary_zone_us)
        });
        let grant = self
            .execution_liveness
            .get_or_insert_with(|| ExecutionLivenessGrant::new(scope, now));
        if !grant.renew(now, due) {
            let failure = runtime.record_stream_failure(PlaybackOutputFailure::StreamInterrupted);
            return Some(RenewZoneExecutionLivenessResponse::OutputTerminated(
                scope.output_termination(failure),
            ));
        }
        Some(RenewZoneExecutionLivenessResponse::Accepted(ExecutionLivenessAck {
            rendered_media: runtime.rendered_media(),
            file_end: runtime.file_end(),
            latency: (budget.is_some() || feedback.file_mix_lead_us.is_some() || feedback.delivery.is_some())
                .then_some(feedback),
            stream_id: scope.stream_id,
            generation: scope.generation,
            participant_epoch: scope.participant_epoch,
            execution_id: scope.execution_id,
            authority_revision: scope.authority_revision,
            boundary_zone_us,
        }))
    }

    pub fn new(session_id: SessionId, device_id: DeviceId) -> Self {
        Self {
            file: None,
            session_id,
            device_id,
            data: PipelineData {
                output_scope: None,
                output_reservation: None,
                runtime_binding_identity: None,
                cleanup_pending_execution: None,
                backend_session_revision: 1,
                transport_metadata: None,
                attached_pcm_runtime: None,
                precise_output_open: false,
                broadcast_sender: None,
                broadcast_consumer_handle: None,
                push_stop_flag: Arc::new(AtomicBool::new(false)),
            },

            retiring_precise_output: None,
            retained_seek_output: None,
            seek_output_deadline: None,
            execution_liveness: None,
            execution_liveness_watchdog: None,
        }
    }

    /// Read the execution actually installed in this session runtime.
    pub fn current_binding(&self) -> Option<StreamExecutionTuple> {
        self.data
            .attached_pcm_runtime
            .as_ref()
            .map(|runtime| runtime.execution())
    }

    pub fn cleanup_binding(&self) -> Option<StreamExecutionTuple> {
        self.data.cleanup_pending_execution
    }
}

impl Drop for PerSessionPipeline {
    fn drop(&mut self) {
        if let Some(watchdog) = self.execution_liveness_watchdog.take() {
            watchdog.abort();
        }
        if let Some(grant) = self.execution_liveness.as_mut() {
            grant.invalidate();
        }
        {
            let PipelineData {
                push_stop_flag,
                broadcast_consumer_handle,
                attached_pcm_runtime,
                ..
            } = &mut self.data;
            {
                push_stop_flag.store(true, Ordering::Release);
                if let Some(handle) = broadcast_consumer_handle.take() {
                    handle.abort();
                }
                if attached_pcm_runtime.is_some() {
                    PCM_STREAM_REGISTRY.remove(&(self.device_id.clone(), self.session_id.clone()));
                }
                if let Some(runtime) = attached_pcm_runtime.take() {
                    runtime.deactivate();
                }
                // DeviceManager remains the owner if the actor dies before an
                // acknowledged exact release; never turn actor loss into a false release.
            }
        }
    }
}

/// LocalDevice 状态
///
/// 维护设备的播放状态和 rodio 资源。
/// 播放位置通过 `Player::get_pos()` 直接获取，无需手动追踪。
#[derive(Default)]
pub(super) struct ClearedSession {
    pub retirement: crate::device_access::RetiredStreamBindings,
    pub finalization: Option<crate::music_player::types::PreciseOutputFinalization>,
}

#[cfg(test)]
impl From<Generation> for ClearedSession {
    fn from(generation: Generation) -> Self {
        Self {
            retirement: generation.into(),
            finalization: None,
        }
    }
}

pub struct LocalDeviceState {
    /// 设备 ID
    pub(super) device_id: DeviceId,
    /// 当前 actor 实例标识。
    pub(super) actor_instance_id: u64,
    /// 设备路由与输出保留的管理者
    pub(super) device_manager: Option<ActorRef<DeviceManagerMessage>>,
    pub(super) lifecycle_clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
    /// cpal 设备句柄（probe 阶段存储，避免重复查询）
    pub(super) cpal_device_handle: Option<cpal::Device>,
    #[cfg(test)]
    pub(super) hermetic_pcm_output: bool,
    #[cfg(test)]
    pub(super) callback_outputs: Option<
        tokio::sync::mpsc::UnboundedSender<(
            sendspin::audio::synced_player::test_support::HeadlessPlayerHarness,
            std::time::Instant,
        )>,
    >,
    #[cfg(test)]
    pub(super) callback_format: Option<(u32, lianyin_share::structs::audio_format::ChannelLayout)>,
    #[cfg(test)]
    pub(super) callback_warmup: Option<(usize, u64)>,
    /// Shared route/lease authority paired with `cpal_device_handle`.
    #[cfg(feature = "sync-kernel")]
    pub(super) output_route: Option<super::output_slot::SharedOutputRoute>,
    /// 手动延迟补偿（ms），来自 ZoneConfig，叠加到 buffer_ms
    /// TODO: 从 ZoneConfig 同步并叠加到 buffer_ms
    #[allow(dead_code)]
    pub(super) manual_delay_ms: f64,
    /// 每条 session 的 pipeline 状态
    pub(super) pipelines: HashMap<SessionId, PerSessionPipeline>,
    /// Actual load workers outlive cancelled replies and evicted pipelines.
    pub(super) source_worker_tasks: crate::music_player::http_range_reader::SourceWorkerTasks,
    /// File inputs can outlive one renderer execution in the same device session.
    pub(super) file_feeds: super::FileFeedExecutor,
    pub(super) file_sessions: HashMap<SessionId, super::file_supply::FileOutputSession>,
    /// 每条 session 的 cleared generation 追踪
    pub(super) cleared_generations: HashMap<SessionId, ClearedSession>,
}

impl Default for LocalDeviceState {
    fn default() -> Self {
        Self {
            device_id: String::new(),
            actor_instance_id: 0,
            device_manager: None,
            lifecycle_clock: Arc::new(
                crate::music_player::sync::lifecycle_clock::TokioPreciseLifecycleClock::default(),
            ),
            cpal_device_handle: None,
            #[cfg(test)]
            hermetic_pcm_output: false,
            #[cfg(test)]
            callback_outputs: None,
            #[cfg(test)]
            callback_format: None,
            #[cfg(test)]
            callback_warmup: None,
            #[cfg(feature = "sync-kernel")]
            output_route: None,
            manual_delay_ms: 0.0,
            pipelines: HashMap::new(),
            cleared_generations: HashMap::new(),
            source_worker_tasks: Default::default(),
            file_feeds: Default::default(),
            file_sessions: Default::default(),
        }
    }
}
