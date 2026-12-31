use crate::music_player::sendspin_adapter::capacity::{
    CapacityBudget, CapacityCompositionError, CapacityEvidenceDto, CapacityLayerSnapshot,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

pub const PROBE_SCHEMA_VERSION: u32 = 5;
pub const CPAL_REVISION: &str = "d25e4dd8ef48dd1086ffff72c62b49ae4f7574fc";
pub const SENDSPIN_REVISION: &str = "bb5fb600d1f9ed088d7f892b1f8684a8faa61f58";
static TEMP_FILE_NONCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbePlatform {
    Desktop,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProbeRunId(String);

impl ProbeRunId {
    pub fn new(value: &str) -> Result<Self, ProbeBlockedReason> {
        if !valid_run_id(value) {
            return Err(ProbeBlockedReason::InvalidConfiguration(
                "invalid opaque run ID".to_owned(),
            ));
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Gate0ProbeConfig {
    platform: ProbePlatform,
    evidence_dir: PathBuf,
    run_id: ProbeRunId,
}

impl Gate0ProbeConfig {
    pub fn new(platform: ProbePlatform, evidence_dir: PathBuf, run_id: &str) -> Result<Self, ProbeBlockedReason> {
        if !evidence_dir.is_absolute() {
            return Err(ProbeBlockedReason::InvalidConfiguration(
                "probe evidence directory must be absolute".to_owned(),
            ));
        }
        Ok(Self {
            platform,
            evidence_dir,
            run_id: ProbeRunId::new(run_id)?,
        })
    }

    pub fn platform(&self) -> ProbePlatform {
        self.platform
    }

    pub fn evidence_dir(&self) -> &Path {
        &self.evidence_dir
    }

    pub fn run_id(&self) -> &ProbeRunId {
        &self.run_id
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkSourceKind {
    Sendspin,
    Cpal,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForkSourceEvidence {
    kind: ForkSourceKind,
    repository: String,
    origin: String,
    upstream: String,
    base: String,
    feature_branch: String,
    package_version: String,
    final_revision: String,
    license: String,
    upstream_sync_strategy: String,
    base_to_final_files: Vec<String>,
    remote_ref_hash: String,
    fresh_fetch_hash: String,
}

impl ForkSourceEvidence {
    pub fn kind(&self) -> ForkSourceKind {
        self.kind
    }

    pub fn final_revision(&self) -> &str {
        &self.final_revision
    }
}

pub fn fixed_fork_source_evidence() -> Vec<ForkSourceEvidence> {
    vec![
        ForkSourceEvidence {
            kind: ForkSourceKind::Sendspin,
            repository: "sendspin-rs".to_owned(),
            origin: "https://github.com/shengyusi-SYS/sendspin-rs.git".to_owned(),
            upstream: "https://github.com/Sendspin/sendspin-rs.git".to_owned(),
            base: "cca6cc116b83f9301787fba4d0e76b8f65e3f785".to_owned(),
            feature_branch: "sys/wasapi-shared-output-format".to_owned(),
            package_version: "sendspin 0.3.6".to_owned(),
            final_revision: SENDSPIN_REVISION.to_owned(),
            license: "MIT OR Apache-2.0".to_owned(),
            upstream_sync_strategy: "reviewed Gate0 patches only; upstream sync requires a new verification batch"
                .to_owned(),
            base_to_final_files: [
                "Cargo.toml",
                "examples/player.rs",
                "src/audio/mod.rs",
                "src/audio/player_contract.rs",
                "src/audio/synced_player.rs",
                "src/sync/clock.rs",
                "src/sync/mod.rs",
                "src/sync/raw_clock.rs",
                "tests/clock_sync.rs",
                "tests/player_contract.rs",
                "tests/protocol_messages.rs",
                "tests/raw_clock.rs",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            remote_ref_hash: SENDSPIN_REVISION.to_owned(),
            fresh_fetch_hash: SENDSPIN_REVISION.to_owned(),
        },
        ForkSourceEvidence {
            kind: ForkSourceKind::Cpal,
            repository: "cpal".to_owned(),
            origin: "https://github.com/shengyusi-SYS/cpal.git".to_owned(),
            upstream: "https://github.com/RustAudio/cpal.git".to_owned(),
            base: "f9651d62f7612b6d1daff798a76c9ddd97ed7b3f".to_owned(),
            feature_branch: "sys/wasapi-shared-output-format".to_owned(),
            package_version: "cpal 0.18.0".to_owned(),
            final_revision: CPAL_REVISION.to_owned(),
            license: "Apache-2.0".to_owned(),
            upstream_sync_strategy:
                "timestamp provenance and upstream WASAPI output format fix; reverify after upstream absorption or rebase"
                    .to_owned(),
            base_to_final_files: [
                "src/host/aaudio/convert.rs",
                "src/host/aaudio/mod.rs",
                "src/host/alsa/mod.rs",
                "src/host/asio/stream.rs",
                "src/host/audioworklet/mod.rs",
                "src/host/coreaudio/ios/mod.rs",
                "src/host/coreaudio/macos/device.rs",
                "src/host/jack/stream.rs",
                "src/host/pipewire/stream.rs",
                "src/host/pulseaudio/stream.rs",
                "src/host/wasapi/device.rs",
                "src/host/wasapi/stream.rs",
                "src/host/webaudio/mod.rs",
                "src/lib.rs",
                "src/timestamp.rs",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            remote_ref_hash: CPAL_REVISION.to_owned(),
            fresh_fetch_hash: CPAL_REVISION.to_owned(),
        },
    ]
}

pub fn validate_fork_source_evidence(evidence: &[ForkSourceEvidence]) -> Result<(), ProbeBlockedReason> {
    if evidence != fixed_fork_source_evidence() {
        return Err(ProbeBlockedReason::SourceEvidenceMismatch);
    }
    let expected = [
        (ForkSourceKind::Sendspin, SENDSPIN_REVISION),
        (ForkSourceKind::Cpal, CPAL_REVISION),
    ];
    if evidence.len() != expected.len() {
        return Err(ProbeBlockedReason::SourceEvidenceMismatch);
    }
    for (kind, revision) in expected {
        let Some(item) = evidence.iter().find(|item| item.kind == kind) else {
            return Err(ProbeBlockedReason::SourceEvidenceMismatch);
        };
        let required_text = [
            &item.repository,
            &item.origin,
            &item.upstream,
            &item.base,
            &item.feature_branch,
            &item.package_version,
            &item.final_revision,
            &item.license,
            &item.upstream_sync_strategy,
            &item.remote_ref_hash,
            &item.fresh_fetch_hash,
        ];
        if required_text.iter().any(|value| value.is_empty())
            || item.base_to_final_files.is_empty()
            || item.base_to_final_files.iter().any(|path| {
                path.is_empty() || Path::new(path).is_absolute() || path.split('/').any(|part| part == "..")
            })
            || item.final_revision != revision
            || item.remote_ref_hash != item.final_revision
            || item.fresh_fetch_hash != item.final_revision
            || item.final_revision.len() != 40
            || !item.final_revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ProbeBlockedReason::SourceEvidenceMismatch);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum DesktopProbePhase {
    Started,
    Finished,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "platform", content = "phase", rename_all = "snake_case")]
pub enum ProbePhase {
    Desktop(DesktopProbePhase),
}

impl ProbePhase {
    pub fn platform(self) -> ProbePlatform {
        match self {
            Self::Desktop(_) => ProbePlatform::Desktop,
        }
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Self::Desktop(DesktopProbePhase::Finished))
    }
}

const DESKTOP_PHASES: &[DesktopProbePhase] = &[DesktopProbePhase::Started, DesktopProbePhase::Finished];
const DESKTOP_PUBLISHED_PHASES: &[DesktopProbePhase] = DESKTOP_PHASES;

#[derive(Clone, Debug, Deserialize, Eq, Error, PartialEq, Serialize)]
pub enum ProbeBlockedReason {
    #[error("probe configuration is invalid: {0}")]
    InvalidConfiguration(String),
    #[error("phase transition is not the exact next edge")]
    IllegalTransition,
    #[error("snapshot schema version is unsupported")]
    SchemaVersionMismatch,
    #[error("snapshot run, platform, or revision tuple does not match")]
    SnapshotIdentityMismatch,
    #[error("snapshot sequence is stale or duplicated")]
    StaleSequence,
    #[error("host polling received a snapshot after a terminal verdict")]
    SnapshotAfterTerminal,
    #[error("snapshot previous phase does not match the last accepted phase")]
    PreviousPhaseMismatch,
    #[error("Passed and Finished must be equivalent and all final evidence must be complete")]
    VerdictPhaseMismatch,
    #[error("scope evidence was captured before terminal callback/stream finalization")]
    PrematureScopeEvidence,
    #[error("scope evidence was captured more than once")]
    DuplicateScopeEvidence,
    #[error("scope finalization did not follow invalidate, final ack, provenance, release, rotate order")]
    ScopeFinalizationOrder,
    #[error("scope evidence does not belong to the required platform scope set")]
    UnknownScopeEvidence,
    #[error("one or more required scope evidence records are missing or unreleased")]
    MissingScopeEvidence,
    #[error("timestamp evidence arithmetic overflowed")]
    TimestampEvidenceOverflow,
    #[error("fork source evidence does not match the fixed reviewed handoff")]
    SourceEvidenceMismatch,
    #[error("capacity evidence is not an owner-derived valid checked composition")]
    CapacityEvidenceRejected,
    #[error("host polling did not accept the complete monotonic probe stream")]
    HostPollingRejected,
    #[error("required platform capability is unavailable: {0}")]
    PlatformCapabilityUnavailable(String),
}

pub fn advance(
    platform: ProbePlatform,
    current: ProbePhase,
    next: ProbePhase,
) -> Result<ProbePhase, ProbeBlockedReason> {
    debug_assert_eq!(current.platform(), platform);
    debug_assert_eq!(next.platform(), platform);
    let valid = match (current, next) {
        (ProbePhase::Desktop(current), ProbePhase::Desktop(next)) => exact_successor(DESKTOP_PHASES, current, next),
    };
    valid.then_some(next).ok_or(ProbeBlockedReason::IllegalTransition)
}

fn exact_successor<T: Copy + Eq>(phases: &[T], current: T, next: T) -> bool {
    phases.windows(2).any(|edge| edge[0] == current && edge[1] == next)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TerminalFinalizationEvidence {
    pub stream_released: bool,
    pub callback_stopped: bool,
    pub final_ack_sequence: u64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TimestampEvidence {
    device_presentation: u64,
    monotonic_fallback: u64,
    unspecified: u64,
    monotonic_violations: u64,
    provenance_callback_count: u64,
}

impl TimestampEvidence {
    pub fn from_output_snapshot(
        snapshot: sendspin::audio::OutputTimestampEvidenceSnapshot,
    ) -> Result<Self, ProbeBlockedReason> {
        let evidence = Self::try_from_counts(
            snapshot.device_presentation(),
            snapshot.monotonic_fallback(),
            snapshot.unspecified(),
            snapshot.monotonic_violations(),
        )?;
        if evidence.provenance_callback_count != snapshot.provenance_callback_count() {
            return Err(ProbeBlockedReason::TimestampEvidenceOverflow);
        }
        Ok(evidence)
    }

    fn try_from_counts(
        device_presentation: u64,
        monotonic_fallback: u64,
        unspecified: u64,
        monotonic_violations: u64,
    ) -> Result<Self, ProbeBlockedReason> {
        let provenance_callback_count = device_presentation
            .checked_add(monotonic_fallback)
            .and_then(|count| count.checked_add(unspecified))
            .ok_or(ProbeBlockedReason::TimestampEvidenceOverflow)?;
        Ok(Self {
            device_presentation,
            monotonic_fallback,
            unspecified,
            monotonic_violations,
            provenance_callback_count,
        })
    }

    pub fn device_presentation(self) -> u64 {
        self.device_presentation
    }

    pub fn monotonic_fallback(self) -> u64 {
        self.monotonic_fallback
    }

    pub fn unspecified(self) -> u64 {
        self.unspecified
    }

    pub fn monotonic_violations(self) -> u64 {
        self.monotonic_violations
    }

    pub fn provenance_callback_count(self) -> u64 {
        self.provenance_callback_count
    }

    fn validate(self) -> Result<(), ProbeBlockedReason> {
        let expected = self
            .device_presentation
            .checked_add(self.monotonic_fallback)
            .and_then(|count| count.checked_add(self.unspecified))
            .ok_or(ProbeBlockedReason::TimestampEvidenceOverflow)?;
        if expected != self.provenance_callback_count {
            return Err(ProbeBlockedReason::TimestampEvidenceOverflow);
        }
        Ok(())
    }

    fn checked_add(self, other: Self) -> Result<Self, ProbeBlockedReason> {
        Self::try_from_counts(
            self.device_presentation
                .checked_add(other.device_presentation)
                .ok_or(ProbeBlockedReason::TimestampEvidenceOverflow)?,
            self.monotonic_fallback
                .checked_add(other.monotonic_fallback)
                .ok_or(ProbeBlockedReason::TimestampEvidenceOverflow)?,
            self.unspecified
                .checked_add(other.unspecified)
                .ok_or(ProbeBlockedReason::TimestampEvidenceOverflow)?,
            self.monotonic_violations
                .checked_add(other.monotonic_violations)
                .ok_or(ProbeBlockedReason::TimestampEvidenceOverflow)?,
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimestampCaptureOutcome {
    Pending,
    Captured,
    Unsupported,
    Error,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ByteObjectCapacityEvidence {
    hard_bytes: u64,
    hard_objects: u64,
    current_bytes: u64,
    current_objects: u64,
    high_water_bytes: u64,
    high_water_objects: u64,
}

impl ByteObjectCapacityEvidence {
    fn from_owner_snapshot(snapshot: CapacityLayerSnapshot) -> Result<Self, ProbeBlockedReason> {
        Ok(Self {
            hard_bytes: usize_to_u64(snapshot.hard_bytes())?,
            hard_objects: usize_to_u64(snapshot.hard_objects())?,
            current_bytes: usize_to_u64(snapshot.current_bytes())?,
            current_objects: usize_to_u64(snapshot.current_objects())?,
            high_water_bytes: usize_to_u64(snapshot.high_water_bytes())?,
            high_water_objects: usize_to_u64(snapshot.high_water_objects())?,
        })
    }

    pub fn hard_bytes(self) -> u64 {
        self.hard_bytes
    }

    pub fn hard_objects(self) -> u64 {
        self.hard_objects
    }

    pub fn current_bytes(self) -> u64 {
        self.current_bytes
    }

    pub fn current_objects(self) -> u64 {
        self.current_objects
    }

    pub fn high_water_bytes(self) -> u64 {
        self.high_water_bytes
    }

    pub fn high_water_objects(self) -> u64 {
        self.high_water_objects
    }

    fn valid(self) -> bool {
        self.current_bytes <= self.hard_bytes
            && self.current_objects <= self.hard_objects
            && self.current_bytes <= self.high_water_bytes
            && self.current_objects <= self.high_water_objects
            && self.high_water_bytes <= self.hard_bytes
            && self.high_water_objects <= self.hard_objects
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RendererCapacityEvidence {
    hard_frames: u64,
    hard_buffers: u64,
    current_frames: u64,
    current_buffers: u64,
    high_water_frames: u64,
    high_water_buffers: u64,
}

impl RendererCapacityEvidence {
    fn from_owner_snapshot(snapshot: sendspin::audio::RendererCapacitySnapshot) -> Result<Self, ProbeBlockedReason> {
        Ok(Self {
            hard_frames: usize_to_u64(snapshot.hard_frames())?,
            hard_buffers: usize_to_u64(snapshot.hard_buffers())?,
            current_frames: usize_to_u64(snapshot.current_frames())?,
            current_buffers: usize_to_u64(snapshot.current_buffers())?,
            high_water_frames: usize_to_u64(snapshot.high_water_frames())?,
            high_water_buffers: usize_to_u64(snapshot.high_water_buffers())?,
        })
    }

    pub fn hard_frames(self) -> u64 {
        self.hard_frames
    }

    pub fn hard_buffers(self) -> u64 {
        self.hard_buffers
    }

    pub fn current_frames(self) -> u64 {
        self.current_frames
    }

    pub fn current_buffers(self) -> u64 {
        self.current_buffers
    }

    pub fn high_water_frames(self) -> u64 {
        self.high_water_frames
    }

    pub fn high_water_buffers(self) -> u64 {
        self.high_water_buffers
    }

    fn valid(self) -> bool {
        self.current_frames <= self.hard_frames
            && self.current_buffers <= self.hard_buffers
            && self.current_frames <= self.high_water_frames
            && self.current_buffers <= self.high_water_buffers
            && self.high_water_frames <= self.hard_frames
            && self.high_water_buffers <= self.hard_buffers
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CapacityBudgetEvidence {
    hard_bytes: u64,
    hard_objects: u64,
    current_bytes: u64,
    current_objects: u64,
    high_water_bytes: u64,
    high_water_objects: u64,
}

impl CapacityBudgetEvidence {
    fn from_owner_budget(budget: CapacityBudget) -> Result<Self, ProbeBlockedReason> {
        Ok(Self {
            hard_bytes: usize_to_u64(budget.hard_bytes())?,
            hard_objects: usize_to_u64(budget.hard_objects())?,
            current_bytes: usize_to_u64(budget.current_bytes())?,
            current_objects: usize_to_u64(budget.current_objects())?,
            high_water_bytes: usize_to_u64(budget.high_water_bytes())?,
            high_water_objects: usize_to_u64(budget.high_water_objects())?,
        })
    }

    pub fn hard_bytes(self) -> u64 {
        self.hard_bytes
    }

    pub fn hard_objects(self) -> u64 {
        self.hard_objects
    }

    pub fn current_bytes(self) -> u64 {
        self.current_bytes
    }

    pub fn current_objects(self) -> u64 {
        self.current_objects
    }

    pub fn high_water_bytes(self) -> u64 {
        self.high_water_bytes
    }

    pub fn high_water_objects(self) -> u64 {
        self.high_water_objects
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapacityCompositionOutcome {
    Composed(CapacityBudgetEvidence),
    InvalidSnapshot,
    Overflow,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProbeCapacityEvidence {
    ingress_transport: ByteObjectCapacityEvidence,
    ingress_body: ByteObjectCapacityEvidence,
    pcm_scratch: ByteObjectCapacityEvidence,
    renderer: RendererCapacityEvidence,
    bytes_per_frame: u64,
    composition: CapacityCompositionOutcome,
}

impl ProbeCapacityEvidence {
    pub(crate) fn from_owner_dto(
        evidence: CapacityEvidenceDto,
        bytes_per_frame: usize,
    ) -> Result<Self, ProbeBlockedReason> {
        if bytes_per_frame == 0 {
            return Err(ProbeBlockedReason::CapacityEvidenceRejected);
        }
        let composition = match CapacityBudget::compose(evidence, bytes_per_frame) {
            Ok(budget) => CapacityCompositionOutcome::Composed(CapacityBudgetEvidence::from_owner_budget(budget)?),
            Err(CapacityCompositionError::InvalidSnapshot) => CapacityCompositionOutcome::InvalidSnapshot,
            Err(CapacityCompositionError::Overflow) => CapacityCompositionOutcome::Overflow,
        };
        let result = Self {
            ingress_transport: ByteObjectCapacityEvidence::from_owner_snapshot(evidence.transport())?,
            ingress_body: ByteObjectCapacityEvidence::from_owner_snapshot(evidence.body())?,
            pcm_scratch: ByteObjectCapacityEvidence::from_owner_snapshot(evidence.scratch())?,
            renderer: RendererCapacityEvidence::from_owner_snapshot(evidence.renderer())?,
            bytes_per_frame: usize_to_u64(bytes_per_frame)?,
            composition,
        };
        result.validate()?;
        Ok(result)
    }

    pub fn ingress_transport(self) -> ByteObjectCapacityEvidence {
        self.ingress_transport
    }

    pub fn ingress_body(self) -> ByteObjectCapacityEvidence {
        self.ingress_body
    }

    pub fn pcm_scratch(self) -> ByteObjectCapacityEvidence {
        self.pcm_scratch
    }

    pub fn renderer(self) -> RendererCapacityEvidence {
        self.renderer
    }

    pub fn bytes_per_frame(self) -> u64 {
        self.bytes_per_frame
    }

    pub fn composition(self) -> CapacityCompositionOutcome {
        self.composition
    }

    fn validate(self) -> Result<(), ProbeBlockedReason> {
        if self.bytes_per_frame == 0 || self.composition != self.recomputed_composition() {
            return Err(ProbeBlockedReason::CapacityEvidenceRejected);
        }
        Ok(())
    }

    fn recomputed_composition(self) -> CapacityCompositionOutcome {
        let layers = [self.ingress_transport, self.ingress_body, self.pcm_scratch];
        if layers.iter().any(|layer| !layer.valid()) || !self.renderer.valid() {
            return CapacityCompositionOutcome::InvalidSnapshot;
        }
        let Some(renderer_hard_bytes) = self.renderer.hard_frames.checked_mul(self.bytes_per_frame) else {
            return CapacityCompositionOutcome::Overflow;
        };
        let Some(renderer_current_bytes) = self.renderer.current_frames.checked_mul(self.bytes_per_frame) else {
            return CapacityCompositionOutcome::Overflow;
        };
        let Some(renderer_high_water_bytes) = self.renderer.high_water_frames.checked_mul(self.bytes_per_frame) else {
            return CapacityCompositionOutcome::Overflow;
        };
        let sum = |values: &[u64]| values.iter().try_fold(0u64, |sum, value| sum.checked_add(*value));
        let Some(hard_bytes) = sum(&[
            layers[0].hard_bytes,
            layers[1].hard_bytes,
            layers[2].hard_bytes,
            renderer_hard_bytes,
        ]) else {
            return CapacityCompositionOutcome::Overflow;
        };
        let Some(hard_objects) = sum(&[
            layers[0].hard_objects,
            layers[1].hard_objects,
            layers[2].hard_objects,
            self.renderer.hard_buffers,
        ]) else {
            return CapacityCompositionOutcome::Overflow;
        };
        let Some(current_bytes) = sum(&[
            layers[0].current_bytes,
            layers[1].current_bytes,
            layers[2].current_bytes,
            renderer_current_bytes,
        ]) else {
            return CapacityCompositionOutcome::Overflow;
        };
        let Some(current_objects) = sum(&[
            layers[0].current_objects,
            layers[1].current_objects,
            layers[2].current_objects,
            self.renderer.current_buffers,
        ]) else {
            return CapacityCompositionOutcome::Overflow;
        };
        let Some(high_water_bytes) = sum(&[
            layers[0].high_water_bytes,
            layers[1].high_water_bytes,
            layers[2].high_water_bytes,
            renderer_high_water_bytes,
        ]) else {
            return CapacityCompositionOutcome::Overflow;
        };
        let Some(high_water_objects) = sum(&[
            layers[0].high_water_objects,
            layers[1].high_water_objects,
            layers[2].high_water_objects,
            self.renderer.high_water_buffers,
        ]) else {
            return CapacityCompositionOutcome::Overflow;
        };
        CapacityCompositionOutcome::Composed(CapacityBudgetEvidence {
            hard_bytes,
            hard_objects,
            current_bytes,
            current_objects,
            high_water_bytes,
            high_water_objects,
        })
    }
}

fn usize_to_u64(value: usize) -> Result<u64, ProbeBlockedReason> {
    u64::try_from(value).map_err(|_| ProbeBlockedReason::CapacityEvidenceRejected)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeRole {
    DesktopPlayback,
}

const DESKTOP_SCOPE_ROLES: &[ScopeRole] = &[ScopeRole::DesktopPlayback];

fn required_scope_roles(platform: ProbePlatform) -> &'static [ScopeRole] {
    match platform {
        ProbePlatform::Desktop => DESKTOP_SCOPE_ROLES,
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FinalScopeTimestampEvidence {
    role: ScopeRole,
    scope_id: String,
    scope_generation: u64,
    route_generation: u64,
    invalidated: bool,
    terminal: TerminalFinalizationEvidence,
    provenance_captured: bool,
    lease_released: bool,
    generation_rotated: bool,
    timestamps: TimestampEvidence,
}

impl FinalScopeTimestampEvidence {
    pub fn role(&self) -> ScopeRole {
        self.role
    }

    pub fn scope_id(&self) -> &str {
        &self.scope_id
    }

    pub fn scope_generation(&self) -> u64 {
        self.scope_generation
    }

    pub fn route_generation(&self) -> u64 {
        self.route_generation
    }

    pub fn terminal(&self) -> &TerminalFinalizationEvidence {
        &self.terminal
    }

    pub fn invalidated(&self) -> bool {
        self.invalidated
    }

    pub fn provenance_captured(&self) -> bool {
        self.provenance_captured
    }

    pub fn lease_released(&self) -> bool {
        self.lease_released
    }

    pub fn generation_rotated(&self) -> bool {
        self.generation_rotated
    }

    pub fn timestamps(&self) -> TimestampEvidence {
        self.timestamps
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScopeFinalizationStage {
    Invalidated,
    FinalAcked,
    LeaseReleased,
    GenerationRotated,
}

#[derive(Clone, Debug)]
struct ScopeEvidenceProgress {
    scope_id: String,
    scope_generation: u64,
    route_generation: u64,
    stage: ScopeFinalizationStage,
    terminal: Option<TerminalFinalizationEvidence>,
    timestamps: Option<TimestampEvidence>,
}

#[derive(Clone, Debug)]
pub struct ScopeEvidenceRegistry {
    platform: ProbePlatform,
    evidence: BTreeMap<ScopeRole, ScopeEvidenceProgress>,
}

impl ScopeEvidenceRegistry {
    pub fn new(platform: ProbePlatform) -> Self {
        Self {
            platform,
            evidence: BTreeMap::new(),
        }
    }

    pub fn record_invalidated(
        &mut self,
        role: ScopeRole,
        scope_id: &str,
        scope_generation: u64,
        route_generation: u64,
    ) -> Result<(), ProbeBlockedReason> {
        if !required_scope_roles(self.platform).contains(&role) || scope_id.is_empty() {
            return Err(ProbeBlockedReason::UnknownScopeEvidence);
        }
        if self.evidence.contains_key(&role)
            || self
                .evidence
                .values()
                .any(|evidence| evidence.scope_id == scope_id || evidence.scope_generation == scope_generation)
        {
            return Err(ProbeBlockedReason::DuplicateScopeEvidence);
        }
        self.evidence.insert(
            role,
            ScopeEvidenceProgress {
                scope_id: scope_id.to_owned(),
                scope_generation,
                route_generation,
                stage: ScopeFinalizationStage::Invalidated,
                terminal: None,
                timestamps: None,
            },
        );
        Ok(())
    }

    pub fn record_final_ack(
        &mut self,
        role: ScopeRole,
        terminal: TerminalFinalizationEvidence,
    ) -> Result<(), ProbeBlockedReason> {
        if !terminal.callback_stopped || !terminal.stream_released || terminal.final_ack_sequence == 0 {
            return Err(ProbeBlockedReason::PrematureScopeEvidence);
        }
        let evidence = self
            .evidence
            .get_mut(&role)
            .ok_or(ProbeBlockedReason::MissingScopeEvidence)?;
        if evidence.stage != ScopeFinalizationStage::Invalidated {
            return Err(ProbeBlockedReason::ScopeFinalizationOrder);
        }
        evidence.stage = ScopeFinalizationStage::FinalAcked;
        evidence.terminal = Some(terminal);
        Ok(())
    }

    pub fn capture_output_snapshot(
        &mut self,
        role: ScopeRole,
        snapshot: sendspin::audio::OutputTimestampEvidenceSnapshot,
    ) -> Result<(), ProbeBlockedReason> {
        self.capture_timestamp_evidence(role, TimestampEvidence::from_output_snapshot(snapshot)?)
    }

    fn capture_timestamp_evidence(
        &mut self,
        role: ScopeRole,
        timestamps: TimestampEvidence,
    ) -> Result<(), ProbeBlockedReason> {
        timestamps.validate()?;
        let evidence = self
            .evidence
            .get_mut(&role)
            .ok_or(ProbeBlockedReason::MissingScopeEvidence)?;
        if evidence.stage != ScopeFinalizationStage::FinalAcked {
            return Err(ProbeBlockedReason::ScopeFinalizationOrder);
        }
        if evidence.timestamps.is_some() {
            return Err(ProbeBlockedReason::DuplicateScopeEvidence);
        }
        evidence.timestamps = Some(timestamps);
        Ok(())
    }

    pub fn record_lease_released(&mut self, role: ScopeRole) -> Result<(), ProbeBlockedReason> {
        let evidence = self
            .evidence
            .get_mut(&role)
            .ok_or(ProbeBlockedReason::MissingScopeEvidence)?;
        if evidence.stage != ScopeFinalizationStage::FinalAcked {
            return Err(ProbeBlockedReason::ScopeFinalizationOrder);
        }
        evidence.stage = ScopeFinalizationStage::LeaseReleased;
        Ok(())
    }

    pub fn record_generation_rotated(&mut self, role: ScopeRole) -> Result<(), ProbeBlockedReason> {
        let evidence = self
            .evidence
            .get_mut(&role)
            .ok_or(ProbeBlockedReason::MissingScopeEvidence)?;
        if evidence.stage != ScopeFinalizationStage::LeaseReleased {
            return Err(ProbeBlockedReason::ScopeFinalizationOrder);
        }
        evidence.stage = ScopeFinalizationStage::GenerationRotated;
        Ok(())
    }

    pub fn checked_aggregate(&self) -> Result<TimestampEvidence, ProbeBlockedReason> {
        let required = required_scope_roles(self.platform);
        if self.evidence.len() != required.len()
            || required.iter().any(|role| {
                self.evidence
                    .get(role)
                    .is_none_or(|evidence| evidence.stage != ScopeFinalizationStage::GenerationRotated)
            })
        {
            return Err(ProbeBlockedReason::MissingScopeEvidence);
        }
        required
            .iter()
            .try_fold(TimestampEvidence::default(), |aggregate, role| {
                aggregate.checked_add(self.evidence[role].timestamps.unwrap_or_default())
            })
    }

    pub fn final_evidence(&self) -> Result<Vec<FinalScopeTimestampEvidence>, ProbeBlockedReason> {
        self.checked_aggregate()?;
        Ok(required_scope_roles(self.platform)
            .iter()
            .map(|role| {
                let evidence = &self.evidence[role];
                FinalScopeTimestampEvidence {
                    role: *role,
                    scope_id: evidence.scope_id.clone(),
                    scope_generation: evidence.scope_generation,
                    route_generation: evidence.route_generation,
                    invalidated: true,
                    terminal: evidence
                        .terminal
                        .clone()
                        .expect("generation-rotated evidence has terminal ack"),
                    provenance_captured: evidence.timestamps.is_some(),
                    lease_released: true,
                    generation_rotated: true,
                    timestamps: evidence.timestamps.unwrap_or_default(),
                }
            })
            .collect())
    }
}

/// Attempts the diagnostic sample without making it an owner-lifecycle edge.
fn capture_scope_provenance<E>(
    registry: &mut ScopeEvidenceRegistry,
    role: ScopeRole,
    capture: impl FnOnce() -> Result<sendspin::audio::OutputTimestampEvidenceSnapshot, E>,
) {
    if let Ok(snapshot) = capture() {
        let _ = registry.capture_output_snapshot(role, snapshot);
    }
}

pub fn validate_provenance_diagnostic_snapshot(timestamps: TimestampEvidence) -> Result<(), ProbeBlockedReason> {
    timestamps.validate()
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeVerdict {
    InProgress,
    Passed,
    Blocked(ProbeBlockedReason),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RevisionTuple {
    pub cpal: String,
    pub sendspin: String,
}

impl Default for RevisionTuple {
    fn default() -> Self {
        Self {
            cpal: CPAL_REVISION.to_owned(),
            sendspin: SENDSPIN_REVISION.to_owned(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProbeSnapshot {
    pub schema_version: u32,
    pub sequence: u64,
    pub run_id: String,
    pub platform: ProbePlatform,
    pub revisions: RevisionTuple,
    pub sources: Vec<ForkSourceEvidence>,
    pub previous_phase: Option<ProbePhase>,
    pub phase: ProbePhase,
    pub scope_timestamps: Vec<FinalScopeTimestampEvidence>,
    pub timestamps: TimestampEvidence,
    pub timestamp_outcome: TimestampCaptureOutcome,
    pub capacity: Option<ProbeCapacityEvidence>,
    pub verdict: ProbeVerdict,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotExpectation {
    pub run_id: String,
    pub platform: ProbePlatform,
    pub revisions: RevisionTuple,
    pub after_sequence: Option<u64>,
    pub previous_phase: Option<ProbePhase>,
}

impl ProbeSnapshot {
    pub fn read(path: &Path) -> Result<Self, ProbeIoError> {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }

    pub fn validate(&self, expected: &SnapshotExpectation) -> Result<(), ProbeBlockedReason> {
        if self.schema_version != PROBE_SCHEMA_VERSION {
            return Err(ProbeBlockedReason::SchemaVersionMismatch);
        }
        if self.run_id != expected.run_id
            || self.platform != expected.platform
            || self.phase.platform() != expected.platform
            || self.revisions != expected.revisions
        {
            return Err(ProbeBlockedReason::SnapshotIdentityMismatch);
        }
        validate_fork_source_evidence(&self.sources)?;
        if self.revisions.cpal != CPAL_REVISION || self.revisions.sendspin != SENDSPIN_REVISION {
            return Err(ProbeBlockedReason::SourceEvidenceMismatch);
        }
        self.timestamps.validate()?;
        if let Some(capacity) = self.capacity {
            capacity.validate()?;
        }
        if expected
            .after_sequence
            .is_some_and(|sequence| self.sequence <= sequence)
        {
            return Err(ProbeBlockedReason::StaleSequence);
        }
        match expected.previous_phase {
            None => {
                if self.previous_phase.is_some()
                    || !matches!(self.phase, ProbePhase::Desktop(DesktopProbePhase::Started))
                {
                    return Err(ProbeBlockedReason::PreviousPhaseMismatch);
                }
            }
            Some(previous) => {
                let blocked_terminalization =
                    matches!(self.verdict, ProbeVerdict::Blocked(_)) && previous == self.phase;
                if self.previous_phase != Some(previous)
                    || (!blocked_terminalization && advance(self.platform, previous, self.phase).is_err())
                {
                    return Err(ProbeBlockedReason::PreviousPhaseMismatch);
                }
            }
        }
        let passed = matches!(self.verdict, ProbeVerdict::Passed);
        if self.phase.is_finished() != passed {
            return Err(ProbeBlockedReason::VerdictPhaseMismatch);
        }
        if passed {
            validate_route_generation_progression(self.platform, &self.scope_timestamps)?;
            validate_final_scope_evidence(self.platform, &self.scope_timestamps)
                .map_err(|_| ProbeBlockedReason::VerdictPhaseMismatch)?;
        }
        Ok(())
    }

    pub fn write_atomic(&self, path: &Path) -> Result<(), ProbeIoError> {
        self.write_atomic_with_replacer(path, replace_file)
    }

    fn write_atomic_with_replacer<F>(&self, path: &Path, replacer: F) -> Result<(), ProbeIoError>
    where
        F: FnOnce(&Path, &Path) -> std::io::Result<()>,
    {
        let parent = path
            .parent()
            .ok_or_else(|| ProbeIoError::InvalidPath(path.to_path_buf()))?;
        fs::create_dir_all(parent)?;
        let nonce = TEMP_FILE_NONCE.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(
            ".{}.{}.{}.{}.tmp",
            self.run_id,
            self.sequence,
            std::process::id(),
            nonce
        ));
        let bytes = serde_json::to_vec_pretty(self)?;
        let mut file = open_private_temporary_file(&temporary)?;
        let mut temporary_guard = TemporaryProbeFile::new(temporary);
        tighten_private_permissions(&file)?;
        file.write_all(&bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        replacer(temporary_guard.path(), path)?;
        temporary_guard.mark_published();
        sync_parent_directory(parent)?;
        Ok(())
    }
}

fn write_private_json_atomic<T: Serialize>(
    value: &T,
    path: &Path,
    run_id: &str,
    sequence: u64,
) -> Result<(), ProbeIoError> {
    let parent = path
        .parent()
        .ok_or_else(|| ProbeIoError::InvalidPath(path.to_path_buf()))?;
    fs::create_dir_all(parent)?;
    let nonce = TEMP_FILE_NONCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".{run_id}.{sequence}.{}.{}.tmp", std::process::id(), nonce));
    let bytes = serde_json::to_vec_pretty(value)?;
    let mut file = open_private_temporary_file(&temporary)?;
    let mut temporary_guard = TemporaryProbeFile::new(temporary);
    tighten_private_permissions(&file)?;
    file.write_all(&bytes)?;
    file.flush()?;
    file.sync_all()?;
    drop(file);
    replace_file(temporary_guard.path(), path)?;
    temporary_guard.mark_published();
    sync_parent_directory(parent)?;
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostSnapshotValidator {
    expectation: SnapshotExpectation,
    terminal: bool,
    accepted_snapshots: Vec<ProbeSnapshot>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostPollingDecision {
    Ignored,
    Accepted,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct HostSnapshotAck {
    schema_version: u32,
    run_id: String,
    sequence: u64,
}

impl HostSnapshotAck {
    fn write_atomic(&self, path: &Path) -> Result<(), ProbeIoError> {
        write_private_json_atomic(self, path, &self.run_id, self.sequence)
    }

    fn read(path: &Path) -> Result<Self, ProbeIoError> {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostPollingReport {
    schema_version: u32,
    run_id: String,
    platform: ProbePlatform,
    revisions: RevisionTuple,
    snapshots_accepted: u64,
    accepted_sequences: Vec<u64>,
    accepted_phases: Vec<ProbePhase>,
    final_sequence: u64,
    final_phase: ProbePhase,
    final_verdict: ProbeVerdict,
}

impl HostPollingReport {
    pub fn read(path: &Path) -> Result<Self, ProbeIoError> {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }

    fn write_atomic(&self, path: &Path) -> Result<(), ProbeIoError> {
        write_private_json_atomic(self, path, &self.run_id, self.final_sequence)
    }

    fn validate_final_desktop(&self, run_id: &str) -> Result<(), ProbeBlockedReason> {
        if self.schema_version != PROBE_SCHEMA_VERSION
            || self.run_id != run_id
            || self.platform != ProbePlatform::Desktop
            || self.revisions != RevisionTuple::default()
            || self.snapshots_accepted != DESKTOP_PUBLISHED_PHASES.len() as u64
            || self.accepted_sequences != (1..=DESKTOP_PUBLISHED_PHASES.len() as u64).collect::<Vec<_>>()
            || self.accepted_phases
                != DESKTOP_PUBLISHED_PHASES
                    .iter()
                    .copied()
                    .map(ProbePhase::Desktop)
                    .collect::<Vec<_>>()
            || self.final_sequence != DESKTOP_PUBLISHED_PHASES.len() as u64
            || self.final_phase != ProbePhase::Desktop(DesktopProbePhase::Finished)
            || self.final_verdict != ProbeVerdict::Passed
        {
            return Err(ProbeBlockedReason::HostPollingRejected);
        }
        Ok(())
    }
}

impl HostSnapshotValidator {
    pub fn new(run_id: String, platform: ProbePlatform, revisions: RevisionTuple) -> Self {
        Self {
            expectation: SnapshotExpectation {
                run_id,
                platform,
                revisions,
                after_sequence: None,
                previous_phase: None,
            },
            terminal: false,
            accepted_snapshots: Vec::new(),
        }
    }

    pub fn accept(&mut self, snapshot: &ProbeSnapshot) -> Result<(), ProbeBlockedReason> {
        if self.terminal {
            return Err(ProbeBlockedReason::SnapshotAfterTerminal);
        }
        snapshot.validate(&self.expectation)?;
        self.expectation.after_sequence = Some(snapshot.sequence);
        self.expectation.previous_phase = Some(snapshot.phase);
        self.terminal = !matches!(snapshot.verdict, ProbeVerdict::InProgress);
        self.accepted_snapshots.push(snapshot.clone());
        Ok(())
    }

    pub fn last_sequence(&self) -> Option<u64> {
        self.expectation.after_sequence
    }

    pub fn last_phase(&self) -> Option<ProbePhase> {
        self.expectation.previous_phase
    }

    pub fn is_terminal(&self) -> bool {
        self.terminal
    }

    fn observe_for_polling(&mut self, snapshot: &ProbeSnapshot) -> Result<HostPollingDecision, ProbeBlockedReason> {
        if let Some(accepted) = self
            .accepted_snapshots
            .iter()
            .find(|accepted| accepted.sequence == snapshot.sequence)
        {
            return if accepted == snapshot {
                Ok(HostPollingDecision::Ignored)
            } else {
                Err(ProbeBlockedReason::StaleSequence)
            };
        }
        self.accept(snapshot)?;
        Ok(HostPollingDecision::Accepted)
    }
}

fn validate_final_scope_evidence(
    platform: ProbePlatform,
    evidence: &[FinalScopeTimestampEvidence],
) -> Result<(), ProbeBlockedReason> {
    let mut registry = ScopeEvidenceRegistry::new(platform);
    for item in evidence {
        if !item.invalidated || !item.lease_released || !item.generation_rotated {
            return Err(ProbeBlockedReason::MissingScopeEvidence);
        }
        registry.record_invalidated(item.role, &item.scope_id, item.scope_generation, item.route_generation)?;
        registry.record_final_ack(item.role, item.terminal.clone())?;
        item.timestamps.validate()?;
        if item.provenance_captured {
            registry.capture_timestamp_evidence(item.role, item.timestamps)?;
        }
        registry.record_lease_released(item.role)?;
        registry.record_generation_rotated(item.role)?;
    }
    Ok(())
}

fn validate_route_generation_progression(
    platform: ProbePlatform,
    evidence: &[FinalScopeTimestampEvidence],
) -> Result<(), ProbeBlockedReason> {
    let generations = required_scope_roles(platform)
        .iter()
        .map(|role| {
            evidence
                .iter()
                .find(|item| item.role == *role)
                .map(|item| item.route_generation)
                .ok_or(ProbeBlockedReason::MissingScopeEvidence)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if generations
        .windows(2)
        .any(|pair| pair[0].checked_add(1) != Some(pair[1]))
    {
        return Err(ProbeBlockedReason::ScopeFinalizationOrder);
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum ProbeIoError {
    #[error("probe evidence path has no parent: {0}")]
    InvalidPath(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

struct TemporaryProbeFile {
    path: PathBuf,
    published: bool,
}

impl TemporaryProbeFile {
    fn new(path: PathBuf) -> Self {
        Self { path, published: false }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn mark_published(&mut self) {
        self.published = true;
    }
}

impl Drop for TemporaryProbeFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(windows)]
struct WindowsLocalAllocation(*mut core::ffi::c_void);

#[cfg(windows)]
impl WindowsLocalAllocation {
    fn new(pointer: *mut core::ffi::c_void) -> std::io::Result<Self> {
        if pointer.is_null() {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(Self(pointer))
        }
    }

    fn as_ptr(&self) -> *mut core::ffi::c_void {
        self.0
    }
}

#[cfg(windows)]
impl Drop for WindowsLocalAllocation {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::LocalFree;
        // SAFETY: this pointer came from a Windows API documented to use
        // LocalAlloc and is released exactly once by this owner.
        unsafe {
            LocalFree(self.0);
        }
    }
}

#[cfg(windows)]
fn current_windows_user_sid_string() -> std::io::Result<String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut raw_token = std::ptr::null_mut();
    // SAFETY: raw_token is a valid out pointer and GetCurrentProcess returns a
    // process pseudo-handle valid in the current process.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken returned a newly owned token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(raw_token) };

    let mut required = 0;
    // SAFETY: the null buffer/zero length query is the documented way to
    // obtain the required TOKEN_USER buffer size.
    unsafe {
        GetTokenInformation(token.as_raw_handle(), TokenUser, std::ptr::null_mut(), 0, &mut required);
    }
    if required == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let word_count = (required as usize).div_ceil(std::mem::size_of::<usize>());
    let mut buffer = vec![0usize; word_count];
    // SAFETY: buffer is aligned for TOKEN_USER, writable for `required`
    // bytes, and token remains live for the call.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: GetTokenInformation initialized a TOKEN_USER at the start of
    // the aligned buffer.
    let token_user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_text = std::ptr::null_mut();
    // SAFETY: token_user.User.Sid is valid while buffer is live; sid_text is a
    // valid out pointer for a LocalAlloc-owned NUL-terminated UTF-16 string.
    if unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_text) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let sid_text_owner = WindowsLocalAllocation::new(sid_text.cast())?;
    wide_windows_string(sid_text_owner.as_ptr().cast())
}

#[cfg(windows)]
fn private_windows_security_descriptor() -> std::io::Result<WindowsLocalAllocation> {
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };

    let user_sid = current_windows_user_sid_string()?;
    let sddl = format!("D:P(A;;FA;;;{user_sid})(A;;FA;;;SY)(A;;FA;;;BA)");
    let encoded: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: encoded is a live NUL-terminated UTF-16 SDDL string and
    // descriptor is a valid out pointer for a LocalAlloc-owned descriptor.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            encoded.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    WindowsLocalAllocation::new(descriptor)
}

#[cfg(windows)]
fn windows_security_descriptor_sddl(descriptor: *mut core::ffi::c_void) -> std::io::Result<String> {
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;

    let mut text = std::ptr::null_mut();
    // SAFETY: descriptor points to a live valid security descriptor and text
    // is a valid out pointer for a LocalAlloc-owned UTF-16 string.
    if unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let text_owner = WindowsLocalAllocation::new(text.cast())?;
    wide_windows_string(text_owner.as_ptr().cast())
}

#[cfg(windows)]
fn windows_handle_has_private_dacl(file: &File, expected: &WindowsLocalAllocation) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, GetKernelObjectSecurity};

    let mut required = 0;
    // SAFETY: the null buffer/zero length query is the documented way to
    // obtain the security descriptor buffer size.
    unsafe {
        GetKernelObjectSecurity(
            file.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut required,
        );
    }
    if required == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let word_count = (required as usize).div_ceil(std::mem::size_of::<usize>());
    let mut buffer = vec![0usize; word_count];
    // SAFETY: buffer is aligned and writable for `required` bytes, and the
    // file handle remains live for the call.
    if unsafe {
        GetKernelObjectSecurity(
            file.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            buffer.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let actual = windows_security_descriptor_sddl(buffer.as_mut_ptr().cast())?;
    let expected = windows_security_descriptor_sddl(expected.as_ptr())?;
    Ok(normalize_windows_dacl_sddl(&actual) == normalize_windows_dacl_sddl(&expected))
}

#[cfg(windows)]
fn normalize_windows_dacl_sddl(sddl: &str) -> String {
    let Some((control, aces)) = sddl.split_once('(') else {
        return sddl.to_owned();
    };
    // SetSecurityInfo may retain SE_DACL_AUTO_INHERITED metadata (`AI`) on a
    // file object. With `P` present and the ACE list exact, this does not
    // permit inheritance or broaden access.
    format!("{}({aces}", control.replace("AI", ""))
}

#[cfg(windows)]
fn wide_windows_string(pointer: *const u16) -> std::io::Result<String> {
    if pointer.is_null() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Windows returned a null UTF-16 string",
        ));
    }
    let mut length = 0;
    // SAFETY: callers only pass NUL-terminated strings returned by Windows.
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: the scan above established the initialized string length.
    String::from_utf16(unsafe { std::slice::from_raw_parts(pointer, length) })
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

#[cfg(all(test, windows))]
fn windows_path_has_private_dacl(path: &Path) -> std::io::Result<bool> {
    let file = File::open(path)?;
    let expected = private_windows_security_descriptor()?;
    windows_handle_has_private_dacl(&file, &expected)
}

fn open_private_temporary_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Foundation::GENERIC_WRITE;
        use windows_sys::Win32::Storage::FileSystem::{READ_CONTROL, WRITE_DAC};
        options.access_mode(GENERIC_WRITE | READ_CONTROL | WRITE_DAC);
    }
    options.open(path)
}

#[cfg(unix)]
fn tighten_private_permissions(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(windows)]
fn tighten_private_permissions(file: &File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetSecurityInfo};
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    };

    let descriptor = private_windows_security_descriptor()?;
    let mut dacl_present = 0;
    let mut dacl_defaulted = 0;
    let mut dacl = std::ptr::null_mut();
    // SAFETY: descriptor owns a valid security descriptor and each output
    // pointer remains live for the duration of the call.
    if unsafe { GetSecurityDescriptorDacl(descriptor.as_ptr(), &mut dacl_present, &mut dacl, &mut dacl_defaulted) } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    if dacl_present == 0 || dacl.is_null() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "private probe security descriptor has no DACL",
        ));
    }
    // SAFETY: the file handle is live and was opened with WRITE_DAC; dacl is
    // owned by descriptor and remains valid for the duration of the call.
    let apply_error = unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    if apply_error != 0 {
        return Err(std::io::Error::from_raw_os_error(apply_error as i32));
    }
    if !windows_handle_has_private_dacl(file, &descriptor)? {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "probe evidence file DACL did not converge to the required protected ACL",
        ));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn tighten_private_permissions(_file: &File) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "probe evidence permissions are not implemented for this platform",
    ))
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) -> std::io::Result<()> {
    File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) -> std::io::Result<()> {
    // MoveFileExW below uses MOVEFILE_WRITE_THROUGH. Rust has no portable
    // directory-handle sync on Windows, so recovery guarantees an old-or-new,
    // fully synced file rather than claiming directory fsync evidence.
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(target_os = "windows")]
fn retry_transient_windows_replace<F>(mut replace: F) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
{
    const MAX_ATTEMPTS: usize = 8;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;

    for attempt in 0..MAX_ATTEMPTS {
        match replace() {
            Ok(()) => return Ok(()),
            Err(error)
                if attempt + 1 < MAX_ATTEMPTS
                    && matches!(
                        error.raw_os_error(),
                        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                    ) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("bounded replace loop always returns")
}

#[cfg(target_os = "windows")]
fn replace_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::FALSE;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination.as_os_str().encode_wide().chain(Some(0)).collect();
    retry_transient_windows_replace(|| {
        // SAFETY: both paths are owned, NUL-terminated UTF-16 buffers and stay
        // alive for the duration of every bounded Win32 call.
        let result = unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result == FALSE {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
}

#[cfg(not(target_os = "android"))]
struct DesktopSnapshotWriter<'a> {
    path: &'a Path,
    run_id: String,
    sequence: u64,
    phase: DesktopProbePhase,
    scope_timestamps: Vec<FinalScopeTimestampEvidence>,
    timestamps: TimestampEvidence,
    timestamp_outcome: TimestampCaptureOutcome,
    capacity: Option<ProbeCapacityEvidence>,
    host_ack_path: Option<PathBuf>,
    terminal_published: bool,
    #[cfg(test)]
    injected_write_failures: std::collections::VecDeque<ProbeBlockedReason>,
}

#[cfg(not(target_os = "android"))]
impl<'a> DesktopSnapshotWriter<'a> {
    fn with_host_ack_path(path: &'a Path, run_id: &str, host_ack_path: Option<PathBuf>) -> Self {
        Self {
            path,
            run_id: run_id.to_owned(),
            sequence: 1,
            phase: DesktopProbePhase::Started,
            scope_timestamps: Vec::new(),
            timestamps: TimestampEvidence::default(),
            timestamp_outcome: TimestampCaptureOutcome::Pending,
            capacity: None,
            host_ack_path,
            terminal_published: false,
            #[cfg(test)]
            injected_write_failures: std::collections::VecDeque::new(),
        }
    }

    #[cfg(test)]
    fn new_without_host_ack(path: &'a Path, run_id: &str) -> Self {
        Self::with_host_ack_path(path, run_id, None)
    }

    fn publish_started(&mut self) -> Result<(), ProbeBlockedReason> {
        self.write(self.sequence, self.phase, None, ProbeVerdict::InProgress)
    }

    fn advance(&mut self, next: DesktopProbePhase) -> Result<(), ProbeBlockedReason> {
        if next != DesktopProbePhase::Finished {
            return Ok(());
        }
        let previous = self.phase;
        advance(
            ProbePlatform::Desktop,
            ProbePhase::Desktop(previous),
            ProbePhase::Desktop(next),
        )?;
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| ProbeBlockedReason::InvalidConfiguration("probe sequence exhausted".to_owned()))?;
        let verdict = if next == DesktopProbePhase::Finished {
            ProbeVerdict::Passed
        } else {
            ProbeVerdict::InProgress
        };
        self.write(sequence, next, Some(ProbePhase::Desktop(previous)), verdict)
    }

    fn publish_blocked(&mut self, reason: ProbeBlockedReason) -> Result<(), ProbeBlockedReason> {
        if self.terminal_published {
            return Ok(());
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| ProbeBlockedReason::InvalidConfiguration("probe sequence exhausted".to_owned()))?;
        self.write(
            sequence,
            self.phase,
            Some(ProbePhase::Desktop(self.phase)),
            ProbeVerdict::Blocked(reason),
        )
    }

    fn write(
        &mut self,
        sequence: u64,
        phase: DesktopProbePhase,
        previous_phase: Option<ProbePhase>,
        verdict: ProbeVerdict,
    ) -> Result<(), ProbeBlockedReason> {
        let terminal = !matches!(&verdict, ProbeVerdict::InProgress);
        let snapshot = ProbeSnapshot {
            schema_version: PROBE_SCHEMA_VERSION,
            sequence,
            run_id: self.run_id.clone(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            sources: fixed_fork_source_evidence(),
            previous_phase,
            phase: ProbePhase::Desktop(phase),
            scope_timestamps: self.scope_timestamps.clone(),
            timestamps: self.timestamps,
            timestamp_outcome: self.timestamp_outcome,
            capacity: self.capacity,
            verdict,
        };
        self.persist_snapshot(&snapshot)?;
        self.sequence = sequence;
        self.phase = phase;
        if terminal {
            self.terminal_published = true;
        }
        self.wait_for_host_ack(snapshot.sequence)
    }

    fn persist_snapshot(&mut self, snapshot: &ProbeSnapshot) -> Result<(), ProbeBlockedReason> {
        #[cfg(test)]
        if let Some(reason) = self.injected_write_failures.pop_front() {
            return Err(reason);
        }
        snapshot
            .write_atomic(self.path)
            .map_err(|_| ProbeBlockedReason::InvalidConfiguration("cannot write probe evidence".to_owned()))
    }

    fn wait_for_host_ack(&self, sequence: u64) -> Result<(), ProbeBlockedReason> {
        let Some(path) = &self.host_ack_path else {
            return Ok(());
        };
        if !path.is_absolute() {
            return Err(ProbeBlockedReason::HostPollingRejected);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            match HostSnapshotAck::read(path) {
                Ok(ack)
                    if ack.schema_version == PROBE_SCHEMA_VERSION
                        && ack.run_id == self.run_id
                        && ack.sequence == sequence =>
                {
                    remove_desktop_handshake_file(path)?;
                    return Ok(());
                }
                Ok(ack)
                    if ack.schema_version == PROBE_SCHEMA_VERSION
                        && ack.run_id == self.run_id
                        && ack.sequence < sequence => {}
                Ok(_) => return Err(ProbeBlockedReason::HostPollingRejected),
                Err(ProbeIoError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(ProbeBlockedReason::HostPollingRejected),
            }
            if std::time::Instant::now() >= deadline {
                return Err(ProbeBlockedReason::HostPollingRejected);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

fn preserve_primary_probe_error(
    primary: ProbeBlockedReason,
    secondary_publish: Result<(), ProbeBlockedReason>,
) -> Result<(), ProbeBlockedReason> {
    if let Err(secondary) = secondary_publish {
        tracing::error!(
            ?primary,
            ?secondary,
            "failed to publish blocked probe status after primary probe failure"
        );
    }
    Err(primary)
}

#[cfg(not(target_os = "android"))]
fn validate_explicit_desktop_device_id(value: &str) -> Result<(), ProbeBlockedReason> {
    let Some((host, device)) = value.split_once(':') else {
        return Err(ProbeBlockedReason::InvalidConfiguration(
            "desktop probe requires a complete CPAL device ID".to_owned(),
        ));
    };
    if value.trim() != value
        || host.is_empty()
        || device.is_empty()
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(ProbeBlockedReason::InvalidConfiguration(
            "desktop probe requires a complete CPAL device ID".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn select_explicit_desktop_device(value: &str) -> Result<(cpal::Device, cpal::DeviceId), ProbeBlockedReason> {
    use cpal::traits::{DeviceTrait, HostTrait};

    validate_explicit_desktop_device_id(value)?;
    let requested: cpal::DeviceId = value.parse().map_err(|_| {
        ProbeBlockedReason::InvalidConfiguration("desktop probe device ID is not a valid CPAL identity".to_owned())
    })?;
    let host = cpal::host_from_id(requested.host()).map_err(|_| {
        ProbeBlockedReason::PlatformCapabilityUnavailable(
            "the explicitly selected desktop audio backend is unavailable".to_owned(),
        )
    })?;
    let device = host.device_by_id(&requested).ok_or_else(|| {
        ProbeBlockedReason::PlatformCapabilityUnavailable(
            "the explicitly selected desktop output device is unavailable".to_owned(),
        )
    })?;
    let actual = device.id().map_err(|_| {
        ProbeBlockedReason::PlatformCapabilityUnavailable(
            "the explicitly selected desktop output identity cannot be read".to_owned(),
        )
    })?;
    if actual != requested || !device.supports_output() {
        return Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
            "the explicitly selected desktop device cannot provide output".to_owned(),
        ));
    }
    Ok((device, actual))
}

fn gate0_clock_sync() -> Result<
    (
        std::sync::Arc<dyn sendspin::sync::Clock>,
        std::sync::Arc<parking_lot::Mutex<sendspin::sync::ClockSync>>,
    ),
    ProbeBlockedReason,
> {
    let clock: std::sync::Arc<dyn sendspin::sync::Clock> = std::sync::Arc::new(sendspin::sync::DefaultClock::new());
    let mut sync = sendspin::sync::ClockSync::new(clock.clone());
    for _ in 0..10 {
        let t1 = clock.now_micros();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let t4 = clock.now_micros();
        if sync.update(t1, t1, t4, t4) != sendspin::sync::ClockUpdateOutcome::Applied {
            return Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
                "Gate0 ClockSync rejected a local monotonic sample".to_owned(),
            ));
        }
    }
    let health = sync.health();
    if !health.synchronized || !health.settled || health.stale {
        return Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
            "Gate0 ClockSync did not reach settled readiness".to_owned(),
        ));
    }
    Ok((clock, std::sync::Arc::new(parking_lot::Mutex::new(sync))))
}

const GATE0_RENDERER_HARD_FRAMES: u64 = 96_000;
const GATE0_RENDERER_HARD_BUFFERS: u64 = 64;
const GATE0_MAX_SAMPLE_RATE: u32 = 960_000;

fn expected_renderer_buffer_count(sample_rate: u32) -> Option<u64> {
    if sample_rate == 0 || sample_rate > GATE0_MAX_SAMPLE_RATE {
        return None;
    }
    let max_chunk_frames = u64::from(sample_rate).min(GATE0_RENDERER_HARD_FRAMES);
    let expected = GATE0_RENDERER_HARD_FRAMES.checked_add(max_chunk_frames.checked_sub(1)?)? / max_chunk_frames;
    (expected <= GATE0_RENDERER_HARD_BUFFERS).then_some(expected)
}

fn gate0_audio_format_for_config(
    sample_rate: u32,
    channels: u16,
) -> Result<sendspin::audio::AudioFormat, ProbeBlockedReason> {
    if channels != 2 || expected_renderer_buffer_count(sample_rate).is_none() {
        return Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
            "the selected output does not expose a bounded stereo configuration".to_owned(),
        ));
    }
    Ok(sendspin::audio::AudioFormat {
        codec: sendspin::audio::Codec::Pcm,
        sample_rate,
        channels: u8::try_from(channels).map_err(|_| {
            ProbeBlockedReason::PlatformCapabilityUnavailable(
                "the selected output channel count is not representable".to_owned(),
            )
        })?,
        bit_depth: 32,
        codec_header: None,
    })
}

fn gate0_audio_format_for_device(device: &cpal::Device) -> Result<sendspin::audio::AudioFormat, ProbeBlockedReason> {
    use cpal::traits::DeviceTrait;

    let supported = device.default_output_config().map_err(|_| {
        ProbeBlockedReason::PlatformCapabilityUnavailable("the selected output configuration is unavailable".to_owned())
    })?;
    gate0_audio_format_for_config(supported.sample_rate().into(), supported.channels())
}

#[cfg(not(target_os = "android"))]
fn map_desktop_open_error(_error: sendspin::audio::OpenError) -> ProbeBlockedReason {
    ProbeBlockedReason::PlatformCapabilityUnavailable(
        "the explicitly selected desktop output rejected the Gate0 contract".to_owned(),
    )
}

fn renderer_health(
    path: &crate::music_player::sendspin_adapter::pcm::Gate0AudioPath,
) -> Result<sendspin::audio::RendererHealthSnapshot, ProbeBlockedReason> {
    if path.player().has_error() {
        return Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
            "the selected output callback reported an error".to_owned(),
        ));
    }
    let health = path.player().renderer_health().map_err(|_| {
        ProbeBlockedReason::PlatformCapabilityUnavailable("the renderer health snapshot is unavailable".to_owned())
    })?;
    if health.fault().is_some() {
        return Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
            "the renderer reported a typed fault".to_owned(),
        ));
    }
    Ok(health)
}

fn wait_for_renderer_health(
    path: &crate::music_player::sendspin_adapter::pcm::Gate0AudioPath,
    timeout: std::time::Duration,
    predicate: impl Fn(sendspin::audio::RendererHealthSnapshot) -> bool,
) -> Result<sendspin::audio::RendererHealthSnapshot, ProbeBlockedReason> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let health = renderer_health(path)?;
        if predicate(health) {
            return Ok(health);
        }
        if std::time::Instant::now() >= deadline {
            return Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
                "the selected output did not reach the required callback state".to_owned(),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn terminal_evidence(
    outcome: sendspin::audio::TerminalOutcome,
    final_ack_sequence: u64,
) -> Result<TerminalFinalizationEvidence, ProbeBlockedReason> {
    let finalization = outcome
        .finalization()
        .ok_or(ProbeBlockedReason::PrematureScopeEvidence)?;
    let evidence = TerminalFinalizationEvidence {
        stream_released: finalization.ack.stream_released(),
        callback_stopped: finalization.ack.callback_stopped(),
        final_ack_sequence,
    };
    if !evidence.stream_released || !evidence.callback_stopped {
        return Err(ProbeBlockedReason::PrematureScopeEvidence);
    }
    Ok(evidence)
}

#[cfg(not(target_os = "android"))]
fn finalize_desktop_scope(
    path: &mut crate::music_player::sendspin_adapter::pcm::Gate0AudioPath,
    registry: &mut ScopeEvidenceRegistry,
    writer: &mut DesktopSnapshotWriter<'_>,
    role: ScopeRole,
    scope_id: &str,
    scope_generation: u64,
    route_generation: u64,
    expected_winner: sendspin::audio::TerminalWinner,
) -> Result<TerminalFinalizationEvidence, ProbeBlockedReason> {
    path.probe_invalidate()
        .map_err(|_| ProbeBlockedReason::ScopeFinalizationOrder)?;
    registry.record_invalidated(role, scope_id, scope_generation, route_generation)?;

    let outcome = path
        .probe_teardown_to_final_ack()
        .map_err(|_| ProbeBlockedReason::ScopeFinalizationOrder)?;
    if outcome
        .finalization()
        .is_none_or(|finalization| finalization.winner != expected_winner)
    {
        return Err(ProbeBlockedReason::ScopeFinalizationOrder);
    }
    let terminal = terminal_evidence(outcome, writer.sequence.saturating_add(1))?;
    registry.record_final_ack(role, terminal.clone())?;

    capture_scope_provenance(registry, role, || path.probe_capture_final_provenance());

    path.probe_release_lease()
        .map_err(|_| ProbeBlockedReason::ScopeFinalizationOrder)?;
    registry.record_lease_released(role)?;

    path.probe_rotate_generation()
        .map_err(|_| ProbeBlockedReason::ScopeFinalizationOrder)?;
    registry.record_generation_rotated(role)?;
    Ok(terminal)
}

#[cfg(not(target_os = "android"))]
fn run_desktop_probe_inner(device_id: &str, writer: &mut DesktopSnapshotWriter<'_>) -> Result<(), ProbeBlockedReason> {
    use crate::music_player::sendspin_adapter::output::OutputOpenFailure;
    use crate::music_player::sendspin_adapter::pcm::{Gate0AudioPath, probe_route_for_device, probe_route_generation};
    use crate::music_player::types::{RendererOutputScope, StreamExecutionTuple, ZoneLifetimeId};
    use lianyin_share::structs::audio_format::ChannelLayout;
    use sendspin::audio::TerminalWinner;

    let (device, actual_id) = select_explicit_desktop_device(device_id)?;
    let route = probe_route_for_device(&device).map_err(map_desktop_open_error)?;
    let (_clock, clock_sync) = gate0_clock_sync()?;
    let format = gate0_audio_format_for_device(&device)?;
    let mut registry = ScopeEvidenceRegistry::new(ProbePlatform::Desktop);
    let generation = probe_route_generation(&route).map_err(map_desktop_open_error)?;
    let lifecycle_id = format!("{}-desktop-smoke", writer.run_id);
    let output_scope = RendererOutputScope::local_precise(
        lifecycle_id.clone(),
        ZoneLifetimeId::new(),
        actual_id.to_string(),
        actual_id.to_string(),
        StreamExecutionTuple::new(uuid::Uuid::now_v7(), generation, 1),
    );
    let mut path = Gate0AudioPath::open(
        route,
        device,
        output_scope,
        format,
        Some(ChannelLayout::Stereo),
        None,
        clock_sync,
    )
    .map_err(|failure| match failure {
        OutputOpenFailure::Open { source } => map_desktop_open_error(source),
        OutputOpenFailure::Cleanup { .. } => ProbeBlockedReason::ScopeFinalizationOrder,
    })?;
    wait_for_renderer_health(&path, std::time::Duration::from_secs(2), |health| {
        health.callback_count() > 0
    })?;

    finalize_desktop_scope(
        &mut path,
        &mut registry,
        writer,
        ScopeRole::DesktopPlayback,
        &lifecycle_id,
        generation,
        generation,
        TerminalWinner::ExplicitTeardown,
    )?;
    writer.scope_timestamps = registry.final_evidence()?;
    writer.timestamps = registry.checked_aggregate()?;
    validate_provenance_diagnostic_snapshot(writer.timestamps)?;
    writer.timestamp_outcome = TimestampCaptureOutcome::Captured;
    writer.advance(DesktopProbePhase::Finished)
}
#[cfg(not(target_os = "android"))]
fn run_desktop_probe_with_host_ack_path(
    device_id: &str,
    run_id: &str,
    evidence_path: &Path,
    host_ack_path: Option<PathBuf>,
) -> Result<(), ProbeBlockedReason> {
    if !valid_run_id(run_id) || !evidence_path.is_absolute() {
        return Err(ProbeBlockedReason::InvalidConfiguration(
            "desktop probe requires an opaque run ID and absolute evidence path".to_owned(),
        ));
    }
    let mut writer = DesktopSnapshotWriter::with_host_ack_path(evidence_path, run_id, host_ack_path);
    writer.publish_started()?;
    match run_desktop_probe_inner(device_id, &mut writer) {
        Ok(()) => Ok(()),
        Err(reason) => {
            let secondary_publish = writer.publish_blocked(reason.clone());
            preserve_primary_probe_error(reason, secondary_publish)
        }
    }
}

#[cfg(not(target_os = "android"))]
fn validate_desktop_host_ack_path(host_ack_path: Option<PathBuf>) -> Result<PathBuf, ProbeBlockedReason> {
    let path = host_ack_path.ok_or(ProbeBlockedReason::HostPollingRejected)?;
    if !path.is_absolute() {
        return Err(ProbeBlockedReason::HostPollingRejected);
    }
    Ok(path)
}

#[cfg(not(target_os = "android"))]
pub fn run_desktop_probe(device_id: &str, run_id: &str, evidence_path: &Path) -> Result<(), ProbeBlockedReason> {
    let host_ack_path =
        validate_desktop_host_ack_path(std::env::var_os("LIANYIN_GATE0_HOST_ACK_PATH").map(PathBuf::from))?;
    run_desktop_probe_with_host_ack_path(device_id, run_id, evidence_path, Some(host_ack_path))
}

#[cfg(not(target_os = "android"))]
pub fn desktop_host_report_path(evidence_path: &Path, run_id: &str) -> Result<PathBuf, ProbeBlockedReason> {
    if !valid_run_id(run_id) || !evidence_path.is_absolute() {
        return Err(ProbeBlockedReason::InvalidConfiguration(
            "desktop host report requires an opaque run ID and absolute evidence path".to_owned(),
        ));
    }
    let parent = evidence_path
        .parent()
        .ok_or_else(|| ProbeBlockedReason::InvalidConfiguration("desktop evidence path has no parent".to_owned()))?;
    Ok(parent.join(format!("{run_id}.host.json")))
}

#[cfg(not(target_os = "android"))]
fn terminate_probe_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(target_os = "android"))]
struct HostAckCleanup {
    path: PathBuf,
    active: bool,
}

#[cfg(not(target_os = "android"))]
fn remove_desktop_handshake_file(path: &Path) -> Result<(), ProbeBlockedReason> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ProbeBlockedReason::HostPollingRejected),
    }
}

#[cfg(not(target_os = "android"))]
fn acknowledge_desktop_snapshot(
    snapshot: &ProbeSnapshot,
    evidence_path: &Path,
    ack_path: &Path,
) -> Result<(), ProbeBlockedReason> {
    // Alternate ownership of the two handshake paths. The host retires every
    // nonterminal status before publishing its ACK; the worker retires that ACK
    // before publishing the next status. The terminal status stays available
    // for the independent final validator.
    if matches!(&snapshot.verdict, ProbeVerdict::InProgress) {
        remove_desktop_handshake_file(evidence_path)?;
    }
    HostSnapshotAck {
        schema_version: PROBE_SCHEMA_VERSION,
        run_id: snapshot.run_id.clone(),
        sequence: snapshot.sequence,
    }
    .write_atomic(ack_path)
    .map_err(|_| ProbeBlockedReason::HostPollingRejected)
}

#[cfg(not(target_os = "android"))]
impl HostAckCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn remove(&self) -> Result<(), ProbeBlockedReason> {
        remove_desktop_handshake_file(&self.path)
    }

    fn finish(mut self) -> Result<(), ProbeBlockedReason> {
        self.remove()?;
        self.active = false;
        Ok(())
    }
}

#[cfg(not(target_os = "android"))]
impl Drop for HostAckCleanup {
    fn drop(&mut self) {
        if self.active {
            let _ = self.remove();
        }
    }
}

#[cfg(not(target_os = "android"))]
pub fn run_desktop_probe_host(device_id: &str, run_id: &str, evidence_path: &Path) -> Result<(), ProbeBlockedReason> {
    if !valid_run_id(run_id) || !evidence_path.is_absolute() {
        return Err(ProbeBlockedReason::InvalidConfiguration(
            "desktop host requires an opaque run ID and absolute evidence path".to_owned(),
        ));
    }
    validate_explicit_desktop_device_id(device_id)?;
    let parent = evidence_path
        .parent()
        .ok_or_else(|| ProbeBlockedReason::InvalidConfiguration("desktop evidence path has no parent".to_owned()))?;
    fs::create_dir_all(parent)
        .map_err(|_| ProbeBlockedReason::InvalidConfiguration("cannot create desktop evidence directory".to_owned()))?;
    let ack_path = parent.join(format!("{run_id}.host-ack.json"));
    let report_path = desktop_host_report_path(evidence_path, run_id)?;
    let ack_cleanup = HostAckCleanup::new(ack_path.clone());
    if evidence_path.exists() || ack_path.exists() || report_path.exists() {
        return Err(ProbeBlockedReason::HostPollingRejected);
    }
    let executable = std::env::current_exe()
        .map_err(|_| ProbeBlockedReason::InvalidConfiguration("cannot resolve desktop probe executable".to_owned()))?;
    let mut child = std::process::Command::new(executable)
        .arg("desktop-worker")
        .arg(run_id)
        .arg(evidence_path)
        .env("LIANYIN_GATE0_DEVICE_ID", device_id)
        .env("LIANYIN_GATE0_HOST_ACK_PATH", &ack_path)
        .spawn()
        .map_err(|_| {
            ProbeBlockedReason::PlatformCapabilityUnavailable("desktop probe worker did not start".to_owned())
        })?;

    let mut validator = HostSnapshotValidator::new(run_id.to_owned(), ProbePlatform::Desktop, RevisionTuple::default());
    let mut snapshots_accepted = 0u64;
    let mut accepted_sequences = Vec::new();
    let mut accepted_phases = Vec::new();
    let mut terminal_snapshot: Option<ProbeSnapshot> = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        if evidence_path.exists() {
            let snapshot = match ProbeSnapshot::read(evidence_path) {
                Ok(snapshot) => snapshot,
                Err(_) => {
                    terminate_probe_child(&mut child);
                    return Err(ProbeBlockedReason::HostPollingRejected);
                }
            };
            match validator.observe_for_polling(&snapshot) {
                Err(_) => {
                    terminate_probe_child(&mut child);
                    return Err(ProbeBlockedReason::HostPollingRejected);
                }
                Ok(HostPollingDecision::Ignored) => {}
                Ok(HostPollingDecision::Accepted) => {
                    snapshots_accepted += 1;
                    accepted_sequences.push(snapshot.sequence);
                    accepted_phases.push(snapshot.phase);
                    acknowledge_desktop_snapshot(&snapshot, evidence_path, &ack_path).map_err(|reason| {
                        terminate_probe_child(&mut child);
                        reason
                    })?;
                    if validator.is_terminal() {
                        terminal_snapshot = Some(snapshot);
                    }
                }
            }
        }

        let child_status = match child.try_wait() {
            Ok(status) => status,
            Err(_) => {
                terminate_probe_child(&mut child);
                return Err(ProbeBlockedReason::HostPollingRejected);
            }
        };
        if let Some(status) = child_status {
            let terminal = terminal_snapshot.ok_or(ProbeBlockedReason::HostPollingRejected)?;
            let result = match (&terminal.verdict, status.success()) {
                (ProbeVerdict::Passed, true) => Ok(()),
                (ProbeVerdict::Blocked(reason), false) => Err(reason.clone()),
                _ => Err(ProbeBlockedReason::HostPollingRejected),
            };
            let report = HostPollingReport {
                schema_version: PROBE_SCHEMA_VERSION,
                run_id: run_id.to_owned(),
                platform: ProbePlatform::Desktop,
                revisions: RevisionTuple::default(),
                snapshots_accepted,
                accepted_sequences,
                accepted_phases,
                final_sequence: terminal.sequence,
                final_phase: terminal.phase,
                final_verdict: terminal.verdict,
            };
            report
                .write_atomic(&report_path)
                .map_err(|_| ProbeBlockedReason::HostPollingRejected)?;
            if result.is_ok() {
                report.validate_final_desktop(run_id)?;
            }
            ack_cleanup.finish()?;
            return result;
        }
        if std::time::Instant::now() >= deadline {
            terminate_probe_child(&mut child);
            return Err(ProbeBlockedReason::HostPollingRejected);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(target_os = "android")]
pub fn run_desktop_probe(_device_id: &str, _run_id: &str, _evidence_path: &Path) -> Result<(), ProbeBlockedReason> {
    Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
        "desktop Gate0 probe is unavailable on Android".to_owned(),
    ))
}

#[cfg(target_os = "android")]
pub fn run_desktop_probe_host(
    _device_id: &str,
    _run_id: &str,
    _evidence_path: &Path,
) -> Result<(), ProbeBlockedReason> {
    Err(ProbeBlockedReason::PlatformCapabilityUnavailable(
        "desktop Gate0 host is unavailable on Android".to_owned(),
    ))
}

pub fn valid_run_id(run_id: &str) -> bool {
    (8..=64).contains(&run_id.len())
        && run_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    fn capacity_evidence() -> ProbeCapacityEvidence {
        let layer = ByteObjectCapacityEvidence {
            hard_bytes: 100,
            hard_objects: 4,
            current_bytes: 0,
            current_objects: 0,
            high_water_bytes: 10,
            high_water_objects: 1,
        };
        ProbeCapacityEvidence {
            ingress_transport: layer,
            ingress_body: layer,
            pcm_scratch: layer,
            renderer: RendererCapacityEvidence {
                hard_frames: 100,
                hard_buffers: 4,
                current_frames: 0,
                current_buffers: 0,
                high_water_frames: 10,
                high_water_buffers: 1,
            },
            bytes_per_frame: 4,
            composition: CapacityCompositionOutcome::Composed(CapacityBudgetEvidence {
                hard_bytes: 700,
                hard_objects: 16,
                current_bytes: 0,
                current_objects: 0,
                high_water_bytes: 70,
                high_water_objects: 4,
            }),
        }
    }

    #[test]
    fn sync_gate0_integration_probe_desktop_has_single_status_to_terminal_edge() {
        assert_eq!(
            advance(
                ProbePlatform::Desktop,
                ProbePhase::Desktop(DesktopProbePhase::Started),
                ProbePhase::Desktop(DesktopProbePhase::Finished),
            ),
            Ok(ProbePhase::Desktop(DesktopProbePhase::Finished))
        );
    }

    #[test]
    fn probe_schema_rejects_stale_sequence_and_identity_mismatch() {
        let snapshot = ProbeSnapshot {
            schema_version: PROBE_SCHEMA_VERSION,
            sequence: 4,
            run_id: "gate0-run-01".to_owned(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            sources: fixed_fork_source_evidence(),
            previous_phase: None,
            phase: ProbePhase::Desktop(DesktopProbePhase::Started),
            scope_timestamps: Vec::new(),
            timestamps: TimestampEvidence::default(),
            timestamp_outcome: TimestampCaptureOutcome::Pending,
            capacity: None,
            verdict: ProbeVerdict::InProgress,
        };
        let mut expected = SnapshotExpectation {
            run_id: snapshot.run_id.clone(),
            platform: snapshot.platform,
            revisions: snapshot.revisions.clone(),
            after_sequence: Some(4),
            previous_phase: None,
        };
        assert_eq!(snapshot.validate(&expected), Err(ProbeBlockedReason::StaleSequence));
        expected.after_sequence = None;
        expected.run_id = "another-run".to_owned();
        assert_eq!(
            snapshot.validate(&expected),
            Err(ProbeBlockedReason::SnapshotIdentityMismatch)
        );
    }

    #[test]
    fn gate0_probe_host_reads_one_complete_atomic_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gate0-run-host.status.json");
        let snapshot = ProbeSnapshot {
            schema_version: PROBE_SCHEMA_VERSION,
            sequence: 1,
            run_id: "gate0-run-host".to_owned(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            sources: fixed_fork_source_evidence(),
            previous_phase: None,
            phase: ProbePhase::Desktop(DesktopProbePhase::Started),
            scope_timestamps: Vec::new(),
            timestamps: TimestampEvidence::default(),
            timestamp_outcome: TimestampCaptureOutcome::Pending,
            capacity: None,
            verdict: ProbeVerdict::InProgress,
        };
        snapshot.write_atomic(&path).unwrap();
        assert_eq!(ProbeSnapshot::read(&path).unwrap(), snapshot);

        fs::write(&path, b"{").unwrap();
        assert!(matches!(ProbeSnapshot::read(&path), Err(ProbeIoError::Json(_))));
    }

    #[test]
    fn desktop_writer_blocks_each_phase_until_external_host_acknowledges_it() {
        let directory = tempfile::tempdir().unwrap();
        let status_path = directory.path().join("gate0-host-handshake.status.json");
        let ack_path = directory.path().join("gate0-host-handshake.host-ack.json");
        let worker_status = status_path.clone();
        let worker_ack = ack_path.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut writer =
                DesktopSnapshotWriter::with_host_ack_path(&worker_status, "gate0-host-handshake", Some(worker_ack));
            writer.publish_started().unwrap();
            writer
                .publish_blocked(ProbeBlockedReason::PlatformCapabilityUnavailable(
                    "synthetic host lifecycle terminal".to_owned(),
                ))
                .unwrap();
            done_tx.send(()).unwrap();
        });

        let mut validator = HostSnapshotValidator::new(
            "gate0-host-handshake".to_owned(),
            ProbePlatform::Desktop,
            RevisionTuple::default(),
        );
        let mut snapshots = Vec::new();
        for expected_sequence in 1..=2 {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let snapshot = loop {
                if let Ok(snapshot) = ProbeSnapshot::read(&status_path) {
                    if snapshot.sequence == expected_sequence {
                        break snapshot;
                    }
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "worker did not publish sequence {expected_sequence}"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            };
            validator.accept(&snapshot).unwrap();
            assert_eq!(
                done_rx.recv_timeout(std::time::Duration::from_millis(25)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout),
                "worker advanced past sequence {expected_sequence} before the external ACK"
            );
            assert_eq!(
                ProbeSnapshot::read(&status_path).unwrap().sequence,
                expected_sequence,
                "published status changed before the external ACK"
            );
            acknowledge_desktop_snapshot(&snapshot, &status_path, &ack_path).unwrap();
            snapshots.push(snapshot);
        }
        worker.join().unwrap();
        assert_eq!(done_rx.recv().unwrap(), ());
        assert!(
            !ack_path.exists(),
            "the worker must retire the exact ACK before exiting"
        );
        assert_eq!(validator.last_sequence(), Some(2));
        assert_eq!(
            validator.last_phase(),
            Some(ProbePhase::Desktop(DesktopProbePhase::Started))
        );

        let snapshot = snapshots.remove(0);
        snapshot.write_atomic(&status_path).unwrap();
        acknowledge_desktop_snapshot(&snapshot, &status_path, &ack_path).unwrap();
        assert!(
            !status_path.exists(),
            "the host must retire a nonterminal status before publishing its ACK"
        );
        assert!(ack_path.exists());
        remove_desktop_handshake_file(&ack_path).unwrap();

        for verdict in [
            ProbeVerdict::Passed,
            ProbeVerdict::Blocked(ProbeBlockedReason::HostPollingRejected),
        ] {
            let mut terminal_snapshot = snapshot.clone();
            terminal_snapshot.verdict = verdict;
            terminal_snapshot.write_atomic(&status_path).unwrap();
            acknowledge_desktop_snapshot(&terminal_snapshot, &status_path, &ack_path).unwrap();
            assert!(
                status_path.exists(),
                "the host must preserve terminal status for final validation"
            );
            assert!(ack_path.exists());
            remove_desktop_handshake_file(&status_path).unwrap();
            remove_desktop_handshake_file(&ack_path).unwrap();
        }
    }

    #[test]
    fn desktop_writer_rejects_wrong_future_and_malformed_host_ack_but_accepts_stale_then_exact() {
        let directory = tempfile::tempdir().unwrap();
        let status_path = directory.path().join("gate0-host-ack-matrix.status.json");
        let ack_path = directory.path().join("gate0-host-ack-matrix.host-ack.json");
        let writer =
            DesktopSnapshotWriter::with_host_ack_path(&status_path, "gate0-host-ack-matrix", Some(ack_path.clone()));

        for ack in [
            HostSnapshotAck {
                schema_version: PROBE_SCHEMA_VERSION + 1,
                run_id: "gate0-host-ack-matrix".to_owned(),
                sequence: 1,
            },
            HostSnapshotAck {
                schema_version: PROBE_SCHEMA_VERSION,
                run_id: "gate0-other-run".to_owned(),
                sequence: 1,
            },
            HostSnapshotAck {
                schema_version: PROBE_SCHEMA_VERSION,
                run_id: "gate0-host-ack-matrix".to_owned(),
                sequence: 2,
            },
        ] {
            ack.write_atomic(&ack_path).unwrap();
            assert_eq!(
                writer.wait_for_host_ack(1),
                Err(ProbeBlockedReason::HostPollingRejected)
            );
        }

        fs::write(&ack_path, b"{").unwrap();
        assert_eq!(
            writer.wait_for_host_ack(1),
            Err(ProbeBlockedReason::HostPollingRejected)
        );

        HostSnapshotAck {
            schema_version: PROBE_SCHEMA_VERSION,
            run_id: "gate0-host-ack-matrix".to_owned(),
            sequence: 0,
        }
        .write_atomic(&ack_path)
        .unwrap();
        let exact_ack_path = ack_path.clone();
        let exact = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            HostSnapshotAck {
                schema_version: PROBE_SCHEMA_VERSION,
                run_id: "gate0-host-ack-matrix".to_owned(),
                sequence: 1,
            }
            .write_atomic(&exact_ack_path)
            .unwrap();
        });
        assert_eq!(writer.wait_for_host_ack(1), Ok(()));
        exact.join().unwrap();
        assert!(
            !ack_path.exists(),
            "the worker must retire the exact ACK before publishing another status"
        );
    }

    #[test]
    fn desktop_host_report_requires_the_complete_finished_stream() {
        let report = HostPollingReport {
            schema_version: PROBE_SCHEMA_VERSION,
            run_id: "gate0-host-report".to_owned(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            snapshots_accepted: DESKTOP_PUBLISHED_PHASES.len() as u64,
            accepted_sequences: (1..=DESKTOP_PUBLISHED_PHASES.len() as u64).collect(),
            accepted_phases: DESKTOP_PUBLISHED_PHASES
                .iter()
                .copied()
                .map(ProbePhase::Desktop)
                .collect(),
            final_sequence: DESKTOP_PUBLISHED_PHASES.len() as u64,
            final_phase: ProbePhase::Desktop(DesktopProbePhase::Finished),
            final_verdict: ProbeVerdict::Passed,
        };
        assert_eq!(report.validate_final_desktop("gate0-host-report"), Ok(()));

        let mut rejected = Vec::new();
        let mut wrong_count = report.clone();
        wrong_count.snapshots_accepted -= 1;
        rejected.push(wrong_count);
        let mut missing_sequence = report.clone();
        missing_sequence.accepted_sequences.pop();
        rejected.push(missing_sequence);
        let mut reordered_sequence = report.clone();
        reordered_sequence.accepted_sequences.swap(0, 1);
        rejected.push(reordered_sequence);
        let mut repeated_sequence = report.clone();
        repeated_sequence.accepted_sequences[1] = repeated_sequence.accepted_sequences[0];
        rejected.push(repeated_sequence);
        let mut missing_phase = report.clone();
        missing_phase.accepted_phases.pop();
        rejected.push(missing_phase);
        let mut reordered_phase = report.clone();
        reordered_phase.accepted_phases.swap(0, 1);
        rejected.push(reordered_phase);
        let mut repeated_phase = report.clone();
        repeated_phase.accepted_phases[1] = repeated_phase.accepted_phases[0];
        rejected.push(repeated_phase);

        for candidate in rejected {
            assert_eq!(
                candidate.validate_final_desktop("gate0-host-report"),
                Err(ProbeBlockedReason::HostPollingRejected)
            );
        }
    }

    #[test]
    fn desktop_host_ack_cleanup_removes_transient_file_on_success_and_early_return() {
        let directory = tempfile::tempdir().unwrap();
        let explicit_path = directory.path().join("explicit.host-ack.json");
        fs::write(&explicit_path, b"ack").unwrap();
        HostAckCleanup::new(explicit_path.clone()).finish().unwrap();
        assert!(!explicit_path.exists());

        let drop_path = directory.path().join("drop.host-ack.json");
        fs::write(&drop_path, b"ack").unwrap();
        {
            let _cleanup = HostAckCleanup::new(drop_path.clone());
        }
        assert!(!drop_path.exists());

        let run_id = "gate0-stale-ack";
        let evidence_path = directory.path().join(format!("{run_id}.status.json"));
        let stale_ack_path = directory.path().join(format!("{run_id}.host-ack.json"));
        fs::write(&stale_ack_path, b"stale").unwrap();
        assert_eq!(
            run_desktop_probe_host("WASAPI:fake-device", run_id, &evidence_path),
            Err(ProbeBlockedReason::HostPollingRejected)
        );
        assert!(!stale_ack_path.exists());

        let blocked_status_path = directory.path().join("blocked.status.json");
        fs::create_dir(&blocked_status_path).unwrap();
        let removable_report_path = directory.path().join("removable.host.json");
        fs::write(&removable_report_path, b"report").unwrap();
        let cleanup = DesktopRawEvidenceCleanup {
            status_path: blocked_status_path.clone(),
            report_path: removable_report_path.clone(),
            active: true,
        };
        assert!(cleanup.finish().is_err());
        assert!(blocked_status_path.is_dir());
        assert!(!removable_report_path.exists());
    }

    #[test]
    fn probe_schema_atomic_write_replaces_complete_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("status.json");
        let mut snapshot = ProbeSnapshot {
            schema_version: PROBE_SCHEMA_VERSION,
            sequence: 1,
            run_id: "gate0-run-atomic".to_owned(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            sources: fixed_fork_source_evidence(),
            previous_phase: None,
            phase: ProbePhase::Desktop(DesktopProbePhase::Started),
            scope_timestamps: Vec::new(),
            timestamps: TimestampEvidence::default(),
            timestamp_outcome: TimestampCaptureOutcome::Pending,
            capacity: None,
            verdict: ProbeVerdict::InProgress,
        };
        snapshot.write_atomic(&path).unwrap();
        snapshot.sequence = 2;
        snapshot.write_atomic(&path).unwrap();
        let decoded: ProbeSnapshot = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(decoded.sequence, 2);

        snapshot.sequence = 3;
        assert!(
            snapshot
                .write_atomic_with_replacer(&path, |_source, _destination| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "injected replace failure",
                    ))
                })
                .is_err()
        );
        let decoded: ProbeSnapshot = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(decoded.sequence, 2);
        assert!(
            fs::read_dir(temp.path()).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        #[cfg(windows)]
        {
            assert!(windows_path_has_private_dacl(&path).unwrap());

            let transient_attempts = std::cell::Cell::new(0);
            retry_transient_windows_replace(|| {
                transient_attempts.set(transient_attempts.get() + 1);
                if transient_attempts.get() < 3 {
                    Err(std::io::Error::from_raw_os_error(32))
                } else {
                    Ok(())
                }
            })
            .unwrap();
            assert_eq!(transient_attempts.get(), 3);

            let permanent_attempts = std::cell::Cell::new(0);
            assert!(
                retry_transient_windows_replace(|| {
                    permanent_attempts.set(permanent_attempts.get() + 1);
                    Err(std::io::Error::from_raw_os_error(5))
                })
                .is_err()
            );
            assert_eq!(permanent_attempts.get(), 1);
        }
    }

    #[test]
    fn sync_gate0_integration_probe_run_id_is_opaque_and_bounded() {
        assert!(valid_run_id("gate0-run_123"));
        assert!(!valid_run_id("short"));
        assert!(!valid_run_id("contains/a/path"));
    }

    fn terminal(callback_stopped: bool, stream_released: bool, sequence: u64) -> TerminalFinalizationEvidence {
        TerminalFinalizationEvidence {
            stream_released,
            callback_stopped,
            final_ack_sequence: sequence,
        }
    }

    fn timestamp(
        device_presentation: u64,
        monotonic_fallback: u64,
        unspecified: u64,
        monotonic_violations: u64,
    ) -> TimestampEvidence {
        TimestampEvidence::try_from_counts(
            device_presentation,
            monotonic_fallback,
            unspecified,
            monotonic_violations,
        )
        .unwrap()
    }

    fn complete_scope(
        registry: &mut ScopeEvidenceRegistry,
        role: ScopeRole,
        scope_id: &str,
        scope_generation: u64,
        route_generation: u64,
        final_ack_sequence: u64,
        timestamps: TimestampEvidence,
    ) {
        registry
            .record_invalidated(role, scope_id, scope_generation, route_generation)
            .unwrap();
        registry
            .record_final_ack(role, terminal(true, true, final_ack_sequence))
            .unwrap();
        registry.capture_timestamp_evidence(role, timestamps).unwrap();
        registry.record_lease_released(role).unwrap();
        registry.record_generation_rotated(role).unwrap();
    }

    #[test]
    fn sync_gate0_integration_provenance_nonzero_counts_are_diagnostic_snapshots() {
        let diagnostic = timestamp(1, 2, 3, 4);

        assert_eq!(diagnostic.device_presentation(), 1);
        assert_eq!(diagnostic.monotonic_fallback(), 2);
        assert_eq!(diagnostic.unspecified(), 3);
        assert_eq!(diagnostic.monotonic_violations(), 4);
        assert_eq!(diagnostic.provenance_callback_count(), 6);
        assert!(validate_provenance_diagnostic_snapshot(diagnostic).is_ok());
    }

    #[test]
    fn sync_gate0_integration_provenance_capture_failure_does_not_block_release_and_rotate() {
        let mut registry = ScopeEvidenceRegistry::new(ProbePlatform::Desktop);
        registry
            .record_invalidated(ScopeRole::DesktopPlayback, "desktop-playback", 1, 1)
            .unwrap();
        registry
            .record_final_ack(ScopeRole::DesktopPlayback, terminal(true, true, 2))
            .unwrap();

        capture_scope_provenance(&mut registry, ScopeRole::DesktopPlayback, || {
            Err::<sendspin::audio::OutputTimestampEvidenceSnapshot, _>("diagnostic unavailable")
        });
        registry.record_lease_released(ScopeRole::DesktopPlayback).unwrap();
        registry.record_generation_rotated(ScopeRole::DesktopPlayback).unwrap();

        let evidence = registry.final_evidence().unwrap();
        let playback = evidence
            .iter()
            .find(|item| item.role() == ScopeRole::DesktopPlayback)
            .unwrap();
        assert!(!playback.provenance_captured());
        assert!(playback.lease_released());
        assert!(playback.generation_rotated());
    }

    #[test]
    fn sync_gate0_integration_provenance_missing_snapshot_rejects_malformed_scope_dto() {
        let mut malformed = timestamp(1, 0, 0, 0);
        malformed.provenance_callback_count = 2;
        let evidence = FinalScopeTimestampEvidence {
            role: ScopeRole::DesktopPlayback,
            scope_id: "desktop-playback".to_owned(),
            scope_generation: 1,
            route_generation: 1,
            invalidated: true,
            terminal: terminal(true, true, 2),
            provenance_captured: false,
            lease_released: true,
            generation_rotated: true,
            timestamps: malformed,
        };

        assert_eq!(
            validate_final_scope_evidence(ProbePlatform::Desktop, &[evidence]),
            Err(ProbeBlockedReason::TimestampEvidenceOverflow)
        );
    }

    #[test]
    fn sync_gate0_integration_provenance_pass_uses_only_integration_safety_evidence() {
        let mut registry = ScopeEvidenceRegistry::new(ProbePlatform::Desktop);
        complete_scope(
            &mut registry,
            ScopeRole::DesktopPlayback,
            "desktop-playback",
            1,
            1,
            2,
            timestamp(1, 2, 3, 4),
        );
        let scope_timestamps = registry.final_evidence().unwrap();
        let snapshot = ProbeSnapshot {
            schema_version: PROBE_SCHEMA_VERSION,
            sequence: 2,
            run_id: "gate0-provenance-diagnostic".to_owned(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            sources: fixed_fork_source_evidence(),
            previous_phase: Some(ProbePhase::Desktop(DesktopProbePhase::Started)),
            phase: ProbePhase::Desktop(DesktopProbePhase::Finished),
            scope_timestamps,
            timestamps: registry.checked_aggregate().unwrap(),
            timestamp_outcome: TimestampCaptureOutcome::Captured,
            capacity: Some(capacity_evidence()),
            verdict: ProbeVerdict::Passed,
        };
        let expected = SnapshotExpectation {
            run_id: snapshot.run_id.clone(),
            platform: snapshot.platform,
            revisions: snapshot.revisions.clone(),
            after_sequence: Some(1),
            previous_phase: snapshot.previous_phase,
        };
        let lifecycle_before = snapshot
            .scope_timestamps
            .iter()
            .map(|scope| {
                (
                    scope.role(),
                    scope.invalidated(),
                    scope.terminal().clone(),
                    scope.lease_released(),
                    scope.generation_rotated(),
                )
            })
            .collect::<Vec<_>>();

        assert!(snapshot.validate(&expected).is_ok());
        assert_eq!(
            lifecycle_before,
            snapshot
                .scope_timestamps
                .iter()
                .map(|scope| {
                    (
                        scope.role(),
                        scope.invalidated(),
                        scope.terminal().clone(),
                        scope.lease_released(),
                        scope.generation_rotated(),
                    )
                })
                .collect::<Vec<_>>()
        );

        let mut diagnostic_free = ScopeEvidenceRegistry::new(ProbePlatform::Desktop);
        for (index, role) in DESKTOP_SCOPE_ROLES.iter().copied().enumerate() {
            diagnostic_free
                .record_invalidated(
                    role,
                    &format!("diagnostic-free-{index}"),
                    index as u64 + 1,
                    index as u64 + 1,
                )
                .unwrap();
            diagnostic_free
                .record_final_ack(role, terminal(true, true, index as u64 + 1))
                .unwrap();
            diagnostic_free.record_lease_released(role).unwrap();
            diagnostic_free.record_generation_rotated(role).unwrap();
        }
        assert_eq!(
            diagnostic_free.checked_aggregate().unwrap(),
            TimestampEvidence::default()
        );
        assert!(
            diagnostic_free
                .final_evidence()
                .unwrap()
                .iter()
                .all(|scope| !scope.provenance_captured())
        );
    }

    #[test]
    fn probe_schema_allows_only_blocked_terminalization_to_repeat_current_phase() {
        let mut snapshot = ProbeSnapshot {
            schema_version: PROBE_SCHEMA_VERSION,
            sequence: 2,
            run_id: "gate0-blocked-terminal".to_owned(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            sources: fixed_fork_source_evidence(),
            previous_phase: Some(ProbePhase::Desktop(DesktopProbePhase::Started)),
            phase: ProbePhase::Desktop(DesktopProbePhase::Started),
            scope_timestamps: Vec::new(),
            timestamps: TimestampEvidence::default(),
            timestamp_outcome: TimestampCaptureOutcome::Pending,
            capacity: None,
            verdict: ProbeVerdict::Blocked(ProbeBlockedReason::PlatformCapabilityUnavailable(
                "test capability unavailable".to_owned(),
            )),
        };
        let expected = SnapshotExpectation {
            run_id: snapshot.run_id.clone(),
            platform: snapshot.platform,
            revisions: snapshot.revisions.clone(),
            after_sequence: Some(1),
            previous_phase: Some(ProbePhase::Desktop(DesktopProbePhase::Started)),
        };
        assert_eq!(snapshot.validate(&expected), Ok(()));
        snapshot.verdict = ProbeVerdict::InProgress;
        assert_eq!(
            snapshot.validate(&expected),
            Err(ProbeBlockedReason::PreviousPhaseMismatch)
        );
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn gate0_probe_desktop_requires_complete_explicit_device_id() {
        for rejected in [
            "",
            "default",
            "0",
            "wasapi:",
            ":opaque",
            " wasapi:opaque",
            "wasapi:opaque ",
        ] {
            assert_eq!(
                validate_explicit_desktop_device_id(rejected),
                Err(ProbeBlockedReason::InvalidConfiguration(
                    "desktop probe requires a complete CPAL device ID".to_owned()
                ))
            );
        }
        assert_eq!(validate_explicit_desktop_device_id("wasapi:opaque-id"), Ok(()));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn gate0_probe_desktop_host_ack_path_fails_closed() {
        assert_eq!(
            validate_desktop_host_ack_path(None),
            Err(ProbeBlockedReason::HostPollingRejected)
        );
        assert_eq!(
            validate_desktop_host_ack_path(Some(PathBuf::from("relative.host-ack.json"))),
            Err(ProbeBlockedReason::HostPollingRejected)
        );

        #[cfg(target_os = "windows")]
        let absolute = PathBuf::from(r"C:\gate0-explicit.host-ack.json");
        #[cfg(not(target_os = "windows"))]
        let absolute = PathBuf::from("/gate0-explicit.host-ack.json");
        assert_eq!(validate_desktop_host_ack_path(Some(absolute.clone())), Ok(absolute));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn gate0_probe_desktop_invalid_explicit_device_persists_typed_blocked_terminal() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gate0-invalid-device.status.json");
        assert_eq!(
            run_desktop_probe_with_host_ack_path("default", "gate0-invalid-device", &path, None),
            Err(ProbeBlockedReason::InvalidConfiguration(
                "desktop probe requires a complete CPAL device ID".to_owned()
            ))
        );
        let snapshot = ProbeSnapshot::read(&path).unwrap();
        assert_eq!(snapshot.sequence, 2);
        assert_eq!(snapshot.phase, ProbePhase::Desktop(DesktopProbePhase::Started));
        assert_eq!(
            snapshot.previous_phase,
            Some(ProbePhase::Desktop(DesktopProbePhase::Started))
        );
        assert_eq!(
            snapshot.verdict,
            ProbeVerdict::Blocked(ProbeBlockedReason::InvalidConfiguration(
                "desktop probe requires a complete CPAL device ID".to_owned()
            ))
        );
        assert!(!serde_json::to_string(&snapshot).unwrap().contains("default"));
    }

    struct DesktopRawEvidenceCleanup {
        status_path: PathBuf,
        report_path: PathBuf,
        active: bool,
    }

    impl DesktopRawEvidenceCleanup {
        fn remove(&self) -> std::io::Result<()> {
            let mut first_error = None;
            for path in [&self.status_path, &self.report_path] {
                match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
            match first_error {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        fn finish(mut self) -> std::io::Result<()> {
            self.remove()?;
            self.active = false;
            Ok(())
        }
    }

    impl Drop for DesktopRawEvidenceCleanup {
        fn drop(&mut self) {
            if self.active {
                let _ = self.remove();
            }
        }
    }

    #[test]
    fn t3_requires_audio_device_sendspin_gate0_integration_desktop_smoke() {
        let path = std::env::var_os("LIANYIN_GATE0_EVIDENCE_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let run_id =
                    std::env::var("LIANYIN_GATE0_RUN_ID").expect("LIANYIN_GATE0_RUN_ID must select one T3 run");
                lianyin_share::development_workspace_root()
                    .expect("Gate0 tests run in the source workspace")
                    .join("target/gate0-evidence/tmp")
                    .join(format!("{run_id}.status.json"))
            });
        assert!(path.is_absolute(), "T3 evidence path must be absolute");
        let run_id = std::env::var("LIANYIN_GATE0_RUN_ID").expect("LIANYIN_GATE0_RUN_ID must match evidence");
        let report_path = desktop_host_report_path(&path, &run_id).expect("derive desktop host report path");
        let raw_cleanup = DesktopRawEvidenceCleanup {
            status_path: path.clone(),
            report_path: report_path.clone(),
            active: true,
        };
        let snapshot = ProbeSnapshot::read(&path).expect("read desktop Gate0 evidence");
        let expected = SnapshotExpectation {
            run_id: run_id.clone(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            after_sequence: None,
            previous_phase: Some(ProbePhase::Desktop(DesktopProbePhase::Started)),
        };
        snapshot
            .validate(&expected)
            .expect("validate final desktop Gate0 evidence");
        assert_eq!(snapshot.phase, ProbePhase::Desktop(DesktopProbePhase::Finished));
        assert_eq!(snapshot.sequence, DESKTOP_PUBLISHED_PHASES.len() as u64);
        let [scope] = snapshot.scope_timestamps.as_slice() else {
            panic!("desktop smoke must publish exactly one canonical scope");
        };
        assert_eq!(scope.role(), ScopeRole::DesktopPlayback);
        assert!(scope.invalidated());
        assert!(scope.terminal().stream_released);
        assert!(scope.terminal().callback_stopped);
        assert!(scope.terminal().final_ack_sequence > 0);
        assert!(scope.lease_released());
        assert!(scope.generation_rotated());
        assert!(
            snapshot.timestamps.provenance_callback_count() > 0,
            "real callback must be observed"
        );
        assert_eq!(snapshot.timestamps.monotonic_violations(), 0);
        HostPollingReport::read(&report_path)
            .expect("read desktop host polling report")
            .validate_final_desktop(&run_id)
            .expect("validate complete desktop host polling report");
        if let Ok(raw_device_id) = std::env::var("LIANYIN_GATE0_DEVICE_ID") {
            let serialized = serde_json::to_string(&snapshot).expect("serialize evidence for redaction check");
            assert!(
                !serialized.contains(&raw_device_id),
                "raw device ID leaked into evidence"
            );
        }
        raw_cleanup
            .finish()
            .expect("remove desktop Gate0 raw status and host report");
    }

    #[test]
    fn probe_schema_finished_pass_requires_complete_released_scope_evidence() {
        let mut registry = ScopeEvidenceRegistry::new(ProbePlatform::Desktop);
        complete_scope(
            &mut registry,
            ScopeRole::DesktopPlayback,
            "desktop-playback",
            1,
            1,
            2,
            timestamp(1, 0, 0, 0),
        );
        let mut snapshot = ProbeSnapshot {
            schema_version: PROBE_SCHEMA_VERSION,
            sequence: 2,
            run_id: "gate0-finished-pass".to_owned(),
            platform: ProbePlatform::Desktop,
            revisions: RevisionTuple::default(),
            sources: fixed_fork_source_evidence(),
            previous_phase: Some(ProbePhase::Desktop(DesktopProbePhase::Started)),
            phase: ProbePhase::Desktop(DesktopProbePhase::Finished),
            scope_timestamps: registry.final_evidence().unwrap(),
            timestamps: registry.checked_aggregate().unwrap(),
            timestamp_outcome: TimestampCaptureOutcome::Captured,
            capacity: Some(capacity_evidence()),
            verdict: ProbeVerdict::Passed,
        };
        let expected = SnapshotExpectation {
            run_id: snapshot.run_id.clone(),
            platform: snapshot.platform,
            revisions: snapshot.revisions.clone(),
            after_sequence: Some(1),
            previous_phase: snapshot.previous_phase,
        };
        assert!(snapshot.validate(&expected).is_ok());

        let mut empty_scope_id = snapshot.clone();
        empty_scope_id.scope_timestamps[0].scope_id.clear();
        assert_eq!(
            empty_scope_id.validate(&expected),
            Err(ProbeBlockedReason::VerdictPhaseMismatch)
        );

        let mut no_provenance = snapshot.clone();
        no_provenance.scope_timestamps[0].provenance_captured = false;
        no_provenance.scope_timestamps[0].timestamps = TimestampEvidence::default();
        assert!(no_provenance.validate(&expected).is_ok());

        for missing_stage in 0..3 {
            let mut incomplete = snapshot.clone();
            let evidence = &mut incomplete.scope_timestamps[0];
            match missing_stage {
                0 => evidence.invalidated = false,
                1 => evidence.lease_released = false,
                2 => evidence.generation_rotated = false,
                _ => unreachable!(),
            }
            assert_eq!(
                incomplete.validate(&expected),
                Err(ProbeBlockedReason::VerdictPhaseMismatch)
            );
        }
        snapshot.scope_timestamps[0].terminal.callback_stopped = false;
        assert_eq!(
            snapshot.validate(&expected),
            Err(ProbeBlockedReason::VerdictPhaseMismatch)
        );
    }

    #[test]
    fn probe_schema_exposes_fixed_source_capacity_consumer_and_typed_timestamp_outcomes() {
        let config = Gate0ProbeConfig::new(
            ProbePlatform::Desktop,
            PathBuf::from("C:/gate0/evidence"),
            "gate0-schema-run",
        )
        .unwrap();
        assert_eq!(config.platform(), ProbePlatform::Desktop);
        assert_eq!(config.run_id().as_str(), "gate0-schema-run");
        assert_eq!(config.evidence_dir(), Path::new("C:/gate0/evidence"));

        let sources = fixed_fork_source_evidence();
        assert_eq!(sources.len(), 2);
        validate_fork_source_evidence(&sources).unwrap();
        let mut altered_sources = sources;
        altered_sources[0].fresh_fetch_hash = "0000000000000000000000000000000000000000".to_owned();
        assert_eq!(
            validate_fork_source_evidence(&altered_sources),
            Err(ProbeBlockedReason::SourceEvidenceMismatch)
        );

        let _owner_consumer: fn(
            crate::music_player::sendspin_adapter::capacity::CapacityEvidenceDto,
            usize,
        ) -> Result<ProbeCapacityEvidence, ProbeBlockedReason> = ProbeCapacityEvidence::from_owner_dto;

        assert_ne!(TimestampCaptureOutcome::Unsupported, TimestampCaptureOutcome::Error);
        assert_ne!(TimestampCaptureOutcome::Pending, TimestampCaptureOutcome::Captured);

        let mut invalid_capacity = capacity_evidence();
        invalid_capacity.ingress_transport.current_bytes = invalid_capacity.ingress_transport.high_water_bytes + 1;
        assert_eq!(
            invalid_capacity.validate(),
            Err(ProbeBlockedReason::CapacityEvidenceRejected)
        );
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn sync_gate0_integration_probe_desktop_terminal_is_single_write_after_ack_failure() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("desktop.status.json");
        let ack_path = temp.path().join("desktop.host-ack.json");
        fs::write(&ack_path, b"{}").unwrap();
        let mut writer =
            DesktopSnapshotWriter::with_host_ack_path(&path, "gate0-desktop-terminal-once", Some(ack_path));

        assert_eq!(
            writer.advance(DesktopProbePhase::Finished),
            Err(ProbeBlockedReason::HostPollingRejected)
        );
        let terminal_bytes = fs::read(&path).unwrap();
        let terminal: ProbeSnapshot = serde_json::from_slice(&terminal_bytes).unwrap();
        assert_eq!(terminal.sequence, 2);
        assert_eq!(terminal.verdict, ProbeVerdict::Passed);

        let _ = writer.publish_blocked(ProbeBlockedReason::HostPollingRejected);
        assert_eq!(fs::read(&path).unwrap(), terminal_bytes);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn sync_gate0_integration_probe_desktop_terminal_write_failure_is_transactional() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("desktop.status.json");
        let mut writer = DesktopSnapshotWriter::new_without_host_ack(&path, "gate0-desktop-terminal-transaction");
        let primary = ProbeBlockedReason::InvalidConfiguration("injected desktop terminal write failure".to_owned());
        writer.injected_write_failures.push_back(primary.clone());

        assert_eq!(writer.advance(DesktopProbePhase::Finished), Err(primary.clone()));
        assert_eq!(writer.phase, DesktopProbePhase::Started);
        assert_eq!(writer.sequence, 1);
        assert_eq!(writer.publish_blocked(primary.clone()), Ok(()));

        let snapshot = ProbeSnapshot::read(&path).unwrap();
        assert_eq!(snapshot.sequence, 2);
        assert_eq!(snapshot.phase, ProbePhase::Desktop(DesktopProbePhase::Started));
        assert_eq!(snapshot.verdict, ProbeVerdict::Blocked(primary));
        snapshot
            .validate(&SnapshotExpectation {
                run_id: "gate0-desktop-terminal-transaction".to_owned(),
                platform: ProbePlatform::Desktop,
                revisions: RevisionTuple::default(),
                after_sequence: Some(1),
                previous_phase: Some(ProbePhase::Desktop(DesktopProbePhase::Started)),
            })
            .unwrap();
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn sync_gate0_integration_probe_desktop_secondary_write_failure_preserves_primary() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("desktop.status.json");
        let mut writer = DesktopSnapshotWriter::new_without_host_ack(&path, "gate0-desktop-double-write-failure");
        let primary = ProbeBlockedReason::InvalidConfiguration("desktop terminal primary".to_owned());
        let secondary = ProbeBlockedReason::InvalidConfiguration("desktop blocked secondary".to_owned());
        writer.injected_write_failures.extend([primary.clone(), secondary]);

        assert_eq!(writer.advance(DesktopProbePhase::Finished), Err(primary.clone()));
        let result = preserve_primary_probe_error(primary.clone(), writer.publish_blocked(primary.clone()));
        assert_eq!(result, Err(primary));
    }
}
