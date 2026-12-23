#![expect(dead_code, reason = "采集完整的播放质量快照，诊断端按需读取部分指标")]
//! Process-local observations of playback. Audio callbacks never write this history.
pub(crate) mod mixing;
pub(crate) mod progress;
pub(crate) mod source_buffer;
mod trace;
#[cfg(not(feature = "local-preview"))]
pub(crate) use trace::overlay_reply;

use super::http_range_reader::ReaderStatsSnapshot;
use super::types::{LoadSource, RendererOutputScope};
use lianyin_share::structs::{
    player_state::ZoneTransportPreference, resource::ResourceReadConstraint, sync_types::SyncSampleFormat,
};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::{
    Arc, LazyLock, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

const WINDOW_CAPACITY: usize = 512;
const SUMMARY_CAPACITY: usize = 128;

pub(crate) fn new_reader_id() -> u64 {
    static NEXT_READER_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_READER_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(feature = "sync-kernel")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeviceChannelConversion {
    MonoToStereo,
    ChannelMapping,
}

#[cfg(feature = "sync-kernel")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DeviceStreamFormat {
    pub rate_hz: u32,
    pub channels: u16,
    pub sample_format: cpal::SampleFormat,
    pub layout: Option<lianyin_share::structs::audio_format::ChannelLayout>,
    pub resampled: bool,
    pub channel_conversion: Option<DeviceChannelConversion>,
}

#[cfg(feature = "sync-kernel")]
impl DeviceStreamFormat {
    pub(super) fn selected(
        config: &cpal::SupportedStreamConfig,
        source: &sendspin::audio::AudioFormat,
        layout: Option<lianyin_share::structs::audio_format::ChannelLayout>,
    ) -> Self {
        let source_channels = u16::from(source.channels);
        let channels = config.channels();
        let channel_conversion = match (source_channels, channels) {
            (same, output) if same == output => None,
            (1, 2) => Some(DeviceChannelConversion::MonoToStereo),
            _ => Some(DeviceChannelConversion::ChannelMapping),
        };
        Self {
            rate_hz: config.sample_rate(),
            channels,
            sample_format: config.sample_format(),
            layout,
            resampled: config.sample_rate() != source.sample_rate,
            channel_conversion,
        }
    }
}

#[cfg(feature = "sync-kernel")]
#[derive(Debug)]
pub(crate) struct OutputQuality {
    pub binding: Option<RendererOutputScope>,
    pub output_instance: u64,
    pub renderer_format: sendspin::audio::AudioFormat,
    pub device_stream_format: Option<DeviceStreamFormat>,
    pub target_gain: f32,
    pub target_muted: bool,
    pub callback: sendspin::audio::SyncDiagnosticsSnapshot,
    pub clock: Option<sendspin::audio::SyncClockDiagnostics>,
    pub health: Option<sendspin::audio::RendererHealthSnapshot>,
    /// Largest magnitude submitted before device adaptation and gain.
    pub input_peak: Option<f32>,
    pub supply_at_underrun: Option<progress::SupplyAtUnderrun>,
    pub ended: bool,
}

#[derive(Debug)]
pub(crate) struct RangeQuality {
    pub reader_id: u64,
    pub generation: u64,
    pub request_id: String,
    pub response_id: Option<String>,
    pub started_at: Instant,
    pub bytes: std::ops::RangeInclusive<u64>,
    pub received: usize,
    pub published: usize,
    pub queued_ms: u64,
    pub headers_ms: Option<u64>,
    pub first_byte_ms: Option<u64>,
    pub longest_poll: std::time::Duration,
    pub outcome: &'static str,
    pub cause: Option<lianyin_share::structs::request::PlaybackSourceCause>,
}

#[derive(Debug)]
pub(crate) enum FileOrigin {
    Local,
    External,
    Peer(String),
}

#[derive(Debug)]
pub(crate) struct FileLocation {
    pub origin: FileOrigin,
    pub resource: Option<ResourceReadConstraint>,
}

impl From<&LoadSource> for FileLocation {
    fn from(source: &LoadSource) -> Self {
        let (origin, resource) = match source {
            LoadSource::QueueAudio { .. } => (FileOrigin::External, None),
            LoadSource::LocalFile { resource, .. } => (FileOrigin::Local, resource.as_ref().map(|r| r.constraint())),
            LoadSource::External { target, .. } => (FileOrigin::External, Some(target.resource.clone())),
            LoadSource::RemoteStream {
                source_endpoint,
                resource,
                ..
            } => (FileOrigin::Peer(source_endpoint.clone()), Some(resource.clone())),
        };
        Self { origin, resource }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FileFormat {
    pub rate_hz: u32,
    pub channels: u16,
    pub layout: Option<symphonia::core::audio::Channels>,
    pub source_bits: Option<u32>,
}

#[derive(Debug)]
pub(crate) struct FilePreparation {
    pub file_id: uuid::Uuid,
    pub location: FileLocation,
    pub reader_id: Option<u64>,
    pub format: FileFormat,
    pub position_ms: u64,
    pub decoded: bool,
}

/// GStreamer raw caps at the decoder output, before audioconvert negotiates
/// the input format accepted by the Zone mixer.
#[derive(Clone, Debug)]
pub(crate) struct NetworkSourceFormat {
    pub sample_format: String,
    pub rate_hz: u32,
    pub channels: u16,
    pub channel_mask: Option<u64>,
    pub interleaved: Option<bool>,
}

#[derive(Clone, Debug)]
pub(crate) struct NetworkInputQuality {
    pub source_id: uuid::Uuid,
    pub acquisition: uuid::Uuid,
    pub hls: Option<bool>,
    pub decoded_format: Option<SyncSampleFormat>,
    pub before_conversion: Option<NetworkSourceFormat>,
    pub delivered_format: Option<SyncSampleFormat>,
    pub buffering_percent: Option<u8>,
    pub reopen_attempts: u32,
    pub buffers: u64,
    pub first_decoded_at: Option<Instant>,
    pub last_decoded_at: Option<Instant>,
    pub last_decoded_frames: usize,
    pub max_decoded_gap: Option<std::time::Duration>,
    pub last_ingress_us: Option<i64>,
    pub max_ingress_gap_us: Option<u64>,
    pub discontinuities: u64,
    pub outcome: Option<lianyin_share::structs::request::PlaybackSourceOutcome>,
}

impl NetworkInputQuality {
    pub(crate) fn new(source_id: uuid::Uuid) -> Self {
        Self {
            source_id,
            acquisition: uuid::Uuid::now_v7(),
            hls: None,
            decoded_format: None,
            before_conversion: None,
            delivered_format: None,
            buffering_percent: None,
            reopen_attempts: 0,
            buffers: 0,
            first_decoded_at: None,
            last_decoded_at: None,
            last_decoded_frames: 0,
            max_decoded_gap: None,
            last_ingress_us: None,
            max_ingress_gap_us: None,
            discontinuities: 0,
            outcome: None,
        }
    }

    pub(crate) fn observe(
        &mut self,
        now: Instant,
        format: SyncSampleFormat,
        frames: usize,
        hls: bool,
        discont: bool,
        ingress: Option<(i64, i64)>,
    ) -> bool {
        let discontinuity = self.buffers > 0 && discont;
        let changed = self.decoded_format != Some(format) || self.hls != Some(hls) || discontinuity;
        self.hls = Some(hls);
        self.decoded_format = Some(format);
        self.first_decoded_at.get_or_insert(now);
        self.last_decoded_frames = frames;
        self.buffers += 1;
        self.discontinuities += u64::from(discontinuity);
        if let Some(last) = self.last_decoded_at.replace(now) {
            self.max_decoded_gap = self.max_decoded_gap.max(Some(now.duration_since(last)));
        }
        if let Some((first, end)) = ingress {
            if let Some(last) = self.last_ingress_us
                && end > last
            {
                let gap = first.saturating_sub(last).max(0) as u64;
                self.max_ingress_gap_us = self.max_ingress_gap_us.max(Some(gap));
            }
            self.last_ingress_us = self.last_ingress_us.max(Some(end));
        }
        changed
    }
}

impl FilePreparation {
    pub(crate) fn new(
        file_id: uuid::Uuid,
        source: &LoadSource,
        reader_id: Option<u64>,
        format: FileFormat,
        position_ms: u64,
        decoded: bool,
    ) -> Self {
        Self {
            file_id,
            location: source.into(),
            reader_id,
            format,
            position_ms,
            decoded,
        }
    }
}

#[derive(Debug)]
pub(crate) struct ConfiguredZone {
    pub zone_id: String,
    pub output_ids: Vec<String>,
    pub preference: ZoneTransportPreference,
}

#[derive(Debug)]
pub(crate) struct PlaybackQualitySnapshot {
    pub host_id: String,
    pub configured: Vec<ConfiguredZone>,
    pub history: QualitySnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ControlState {
    pub execution_id: Option<uuid::Uuid>,
    pub playback: lianyin_share::structs::player_state::PlaybackState,
    pub intent: lianyin_share::structs::player_state::PlaybackState,
    pub user_pause: bool,
}

impl crate::handler::Handler {
    pub(crate) fn playback_quality_snapshot(&self) -> anyhow::Result<PlaybackQualitySnapshot> {
        let configured = self
            .db
            .get_saved_zone_settings()?
            .into_iter()
            .map(|zone| {
                let mut output_ids = zone.device_ids;
                for relation in zone.remote_device_relations {
                    if !output_ids.contains(&relation.stable_device_id) {
                        output_ids.push(relation.stable_device_id);
                    }
                }
                ConfiguredZone {
                    zone_id: zone.id,
                    output_ids,
                    preference: zone.transport_preference,
                }
            })
            .collect();
        Ok(PlaybackQualitySnapshot {
            host_id: self.local_endpoint_id().to_owned(),
            configured,
            history: snapshot(),
        })
    }
}

#[derive(Debug)]
pub(crate) enum QualityEvent {
    #[cfg(feature = "sync-kernel")]
    Output(OutputQuality),
    Control {
        zone_id: String,
        lifetime: super::types::ZoneLifetimeId,
        state: ControlState,
    },
    OutputTiming {
        execution: uuid::Uuid,
        attempt: uuid::Uuid,
        output_id: String,
        budget: Option<lianyin_share::structs::request::OutputPlaybackBudget>,
        feedback: lianyin_share::structs::request::OutputLatencyFeedback,
        source_to_output_us: Option<i64>,
    },
    #[cfg(not(feature = "local-preview"))]
    Connection(crate::audio_transfer::ConnectionWindow),
    #[cfg(not(feature = "local-preview"))]
    RequestBound(crate::audio_transfer::MediaBinding),
    #[cfg(not(feature = "local-preview"))]
    Transfer(crate::audio_transfer::TransferObservation),
    Range(RangeQuality),
    Reader {
        reader_id: u64,
        sample: ReaderStatsSnapshot,
        ended: bool,
    },
    FilePrepared(FilePreparation),
    SourceBuffer(source_buffer::SourceBufferSample),
    /// The finite source uses a converter to meet the downstream PCM format.
    FileConversion {
        file_id: uuid::Uuid,
        reader_id: Option<u64>,
        decoded: SyncSampleFormat,
        target: SyncSampleFormat,
    },
    FileOutput {
        binding: RendererOutputScope,
        file_id: uuid::Uuid,
        reader_id: Option<u64>,
    },
    RemoteAttachment {
        binding: RendererOutputScope,
        stream: super::types::StreamExecutionTuple,
        session_id: String,
    },
    RelationEnded {
        started: Arc<Observation>,
    },
    OutputBound {
        execution_id: uuid::Uuid,
        binding: RendererOutputScope,
        stream: super::types::StreamExecutionTuple,
        source_id: uuid::Uuid,
        actual_supply: ZoneTransportPreference,
        file_source: Option<FileLocation>,
        transport: lianyin_share::structs::transport_profile::TransportProfileMetadata,
        mapping: lianyin_share::structs::request::PreciseExecutionMapping,
    },
    NetworkInput(NetworkInputQuality),
    InputBoundary {
        execution: uuid::Uuid,
        event: super::zone_audio::InputEvent,
        scheduled_zone_us: Option<i64>,
    },
    Mix {
        site: mixing::MixSite,
        processed_samples: u64,
        attenuated_samples: u64,
        ended: bool,
    },
    Input {
        zone_id: String,
        input_id: uuid::Uuid,
        execution: Option<uuid::Uuid>,
        source_id: Option<uuid::Uuid>,
        source_peer: Option<iroh::EndpointId>,
        purpose: lianyin_share::structs::audio_input::AudioInputPurpose,
        state: InputState,
    },
}

#[derive(Debug)]
pub(crate) enum InputState {
    Preparing,
    Running,
    Completed,
    Stopped,
    Replaced,
    ExecutionFailed,
    SourceFailed(lianyin_share::structs::request::PlaybackSourceFailure),
}

pub(crate) fn input_event(
    request: &lianyin_share::structs::audio_input::AudioInputRequest,
    execution: Option<uuid::Uuid>,
) -> QualityEvent {
    use lianyin_share::structs::audio_input::{AudioInputRequestStatus, AudioInputResult};
    let state = match &request.status {
        AudioInputRequestStatus::Preparing => InputState::Preparing,
        AudioInputRequestStatus::Running => InputState::Running,
        AudioInputRequestStatus::Ended { result } => match result {
            AudioInputResult::Normal => InputState::Completed,
            AudioInputResult::Stopped => InputState::Stopped,
            AudioInputResult::Replaced => InputState::Replaced,
            AudioInputResult::ExecutionFailed { .. } => InputState::ExecutionFailed,
            AudioInputResult::Failed { failure } => InputState::SourceFailed(*failure),
        },
    };
    QualityEvent::Input {
        zone_id: request.zone_id.clone(),
        input_id: request.id,
        execution,
        source_id: request.source_id,
        source_peer: request.source_endpoint_id,
        purpose: request.purpose,
        state,
    }
}

#[derive(Debug)]
pub(crate) struct Observation {
    pub at: Instant,
    pub event: QualityEvent,
}

#[derive(Debug)]
pub(crate) struct QualitySnapshot {
    pub process_instance: uuid::Uuid,
    pub active: Vec<Arc<Observation>>,
    pub recent: Vec<Arc<Observation>>,
    pub ended: Vec<Arc<Observation>>,
}

pub(crate) trait LiveObservation: Send + Sync + 'static {
    fn at(&self, now: Instant) -> Arc<Observation>;
}

impl LiveObservation for Mutex<NetworkInputQuality> {
    fn at(&self, now: Instant) -> Arc<Observation> {
        Arc::new(Observation {
            at: now,
            event: QualityEvent::NetworkInput(self.lock().clone()),
        })
    }
}

/// The playback object owns this handle for as long as the relation exists.
#[derive(Debug)]
pub(crate) struct LiveFact(Arc<Observation>);

impl LiveFact {
    pub(crate) fn event(&self) -> &QualityEvent {
        &self.0.event
    }
}

impl Drop for LiveFact {
    fn drop(&mut self) {
        if matches!(
            &self.0.event,
            QualityEvent::OutputBound { .. } | QualityEvent::RemoteAttachment { .. } | QualityEvent::FileOutput { .. }
        ) {
            record(
                QualityEvent::RelationEnded {
                    started: self.0.clone(),
                },
                true,
            );
        }
    }
}

impl LiveObservation for LiveFact {
    fn at(&self, _: Instant) -> Arc<Observation> {
        self.0.clone()
    }
}

struct History {
    process_instance: uuid::Uuid,
    active: Vec<Weak<dyn LiveObservation>>,
    recent: VecDeque<Arc<Observation>>,
    ended: VecDeque<Arc<Observation>>,
}

static HISTORY: LazyLock<Mutex<History>> = LazyLock::new(|| {
    Mutex::new(History {
        process_instance: uuid::Uuid::new_v4(),
        active: Vec::new(),
        recent: VecDeque::new(),
        ended: VecDeque::new(),
    })
});

fn append(queue: &mut VecDeque<Arc<Observation>>, limit: usize, item: Arc<Observation>) {
    if queue.len() == limit {
        queue.pop_front();
    }
    queue.push_back(item);
}

impl History {
    fn push(&mut self, event: QualityEvent, ended: bool) -> Arc<Observation> {
        let item = Arc::new(Observation {
            at: Instant::now(),
            event,
        });
        if ended {
            append(&mut self.ended, SUMMARY_CAPACITY, Arc::clone(&item));
        }
        append(&mut self.recent, WINDOW_CAPACITY, item.clone());
        item
    }

    fn track(&mut self, value: Arc<dyn LiveObservation>) {
        self.active.retain(|entry| entry.strong_count() != 0);
        self.active.push(Arc::downgrade(&value));
    }
}

pub(crate) fn track<T: LiveObservation>(value: &Arc<T>) {
    HISTORY.lock().track(value.clone());
}

pub(crate) fn retain(event: QualityEvent) -> Arc<LiveFact> {
    let mut history = HISTORY.lock();
    let fact = Arc::new(LiveFact(history.push(event, false)));
    history.track(fact.clone());
    drop(history);
    trace::event(fact.event());
    fact
}

pub(crate) fn record(event: QualityEvent, ended: bool) {
    let observation = HISTORY.lock().push(event, ended);
    trace::event(&observation.event);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_history_keeps_terminal_summaries_after_live_windows_roll_over() {
        let mut history = History {
            process_instance: uuid::Uuid::new_v4(),
            active: Vec::new(),
            recent: VecDeque::new(),
            ended: VecDeque::new(),
        };
        let sample = |id, ended| QualityEvent::Reader {
            reader_id: id,
            sample: Default::default(),
            ended,
        };
        let active = Arc::new(LiveFact(history.push(sample(3, false), false)));
        history.track(active.clone());
        history.push(sample(1, true), true);
        let stopped = Arc::clone(&history.ended[0]);
        for _ in 0..WINDOW_CAPACITY {
            history.push(sample(2, false), false);
        }
        assert_eq!(history.recent.len(), WINDOW_CAPACITY);
        assert!(history.recent.iter().all(|record| !Arc::ptr_eq(record, &stopped)));
        assert!(Arc::ptr_eq(history.ended.back().unwrap(), &stopped));
        let observed = history.active[0].upgrade().expect("the owner is still reading");
        assert!(Arc::ptr_eq(&observed.at(Instant::now()), &active.0));
        drop(observed);
        drop(active);
        assert!(history.active[0].upgrade().is_none());
        for _ in 0..SUMMARY_CAPACITY {
            history.push(sample(2, true), true);
        }
        assert_eq!(history.ended.len(), SUMMARY_CAPACITY);
        assert!(history.ended.iter().all(|record| !Arc::ptr_eq(record, &stopped)));
    }
}

/// A read takes references to the existing samples. Collection continues after it returns.
pub(crate) fn snapshot() -> QualitySnapshot {
    let history = HISTORY.lock();
    let owners: Vec<_> = history.active.iter().filter_map(Weak::upgrade).collect();
    let mut snapshot = QualitySnapshot {
        process_instance: history.process_instance,
        active: Vec::new(),
        recent: history.recent.iter().cloned().collect(),
        ended: history.ended.iter().cloned().collect(),
    };
    drop(history);
    let now = Instant::now();
    snapshot.active = owners.iter().map(|owner| owner.at(now)).collect();
    snapshot
}
