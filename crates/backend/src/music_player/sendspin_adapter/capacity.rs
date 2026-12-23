#[cfg(any(test, feature = "sync-gate0-probe"))]
use sendspin::audio::RendererCapacitySnapshot;
use std::sync::{Arc, Mutex};

pub(crate) const TRANSPORT_HARD_BYTES: usize = 1_048_576;
pub(crate) const TRANSPORT_HARD_OBJECTS: usize = 32;
pub(crate) const BODY_HARD_BYTES: usize = 2_097_152;
pub(crate) const BODY_HARD_OBJECTS: usize = 8;
pub(crate) const SCRATCH_HARD_BYTES: usize = 2_097_152;
pub(crate) const SCRATCH_HARD_OBJECTS: usize = 4;

/// The common output queue holds the start window plus the producer catch-up
/// window, with one further slot for the final block. Reserve that slot for EOF.
pub(crate) const PREFIX_SPAN_LIMIT: usize = {
    use crate::music_player::sync::queue_depth::{
        PRECISE_MAX_PRODUCER_CATCH_UP_MS, PRECISE_MAX_START_LEAD_MS, PRECISE_PRODUCER_CHUNKS_PER_SECOND,
    };
    ((PRECISE_MAX_START_LEAD_MS + PRECISE_MAX_PRODUCER_CATCH_UP_MS) as usize * PRECISE_PRODUCER_CHUNKS_PER_SECOND)
        .div_ceil(1000)
};

pub(crate) fn prepared_frame_limit(format: lianyin_share::structs::sync_types::SyncSampleFormat, opus: bool) -> usize {
    use crate::music_player::sync::opus::OPUS_PACKET_FRAMES;
    use crate::music_player::sync::queue_depth::{PRECISE_MAX_PRODUCER_CATCH_UP_MS, PRECISE_MAX_RENDERER_CHUNK_FRAMES};

    let catch_up = (u64::from(format.rate_hz()) * PRECISE_MAX_PRODUCER_CATCH_UP_MS / 1000)
        .min(PRECISE_MAX_RENDERER_CHUNK_FRAMES as u64) as usize;
    let packet_margin = if opus { OPUS_PACKET_FRAMES } else { 0 };
    let frame_bytes = usize::from(format.frame_size_bytes());
    (catch_up + packet_margin).min(SCRATCH_HARD_BYTES.checked_div(frame_bytes).unwrap_or(0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CapacityRejection {
    Overflow,
    HardLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AccountingState {
    hard_bytes: usize,
    hard_objects: usize,
    current_bytes: usize,
    current_objects: usize,
    high_water_bytes: usize,
    high_water_objects: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct CapacityAccounting {
    state: Arc<Mutex<AccountingState>>,
}

impl CapacityAccounting {
    pub(crate) fn new(hard_bytes: usize, hard_objects: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(AccountingState {
                hard_bytes,
                hard_objects,
                current_bytes: 0,
                current_objects: 0,
                high_water_bytes: 0,
                high_water_objects: 0,
            })),
        }
    }

    pub(crate) fn try_reserve(&self, bytes: usize) -> Result<ReservationGuard, CapacityRejection> {
        let mut state = self.state.lock().expect("capacity accounting mutex poisoned");
        let next_bytes = state
            .current_bytes
            .checked_add(bytes)
            .ok_or(CapacityRejection::Overflow)?;
        let next_objects = state
            .current_objects
            .checked_add(1)
            .ok_or(CapacityRejection::Overflow)?;
        if next_bytes > state.hard_bytes || next_objects > state.hard_objects {
            return Err(CapacityRejection::HardLimit);
        }
        state.current_bytes = next_bytes;
        state.current_objects = next_objects;
        state.high_water_bytes = state.high_water_bytes.max(next_bytes);
        state.high_water_objects = state.high_water_objects.max(next_objects);
        Ok(ReservationGuard {
            owner: self.clone(),
            bytes,
            released: false,
        })
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    fn snapshot(&self) -> CapacityLayerSnapshot {
        let state = *self.state.lock().expect("capacity accounting mutex poisoned");
        CapacityLayerSnapshot {
            hard_bytes: state.hard_bytes,
            hard_objects: state.hard_objects,
            current_bytes: state.current_bytes,
            current_objects: state.current_objects,
            high_water_bytes: state.high_water_bytes,
            high_water_objects: state.high_water_objects,
        }
    }
}

#[derive(Debug)]
pub(crate) struct ReservationGuard {
    owner: CapacityAccounting,
    bytes: usize,
    released: bool,
}

impl Drop for ReservationGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let mut state = self.owner.state.lock().expect("capacity accounting mutex poisoned");
        state.current_bytes -= self.bytes;
        state.current_objects -= 1;
        self.released = true;
    }
}

impl ReservationGuard {
    pub(crate) fn try_resize(&mut self, bytes: usize) -> Result<(), CapacityRejection> {
        let mut state = self.owner.state.lock().expect("capacity accounting mutex poisoned");
        let retained_bytes = state
            .current_bytes
            .checked_sub(self.bytes)
            .ok_or(CapacityRejection::Overflow)?;
        let next_bytes = retained_bytes.checked_add(bytes).ok_or(CapacityRejection::Overflow)?;
        if next_bytes > state.hard_bytes {
            return Err(CapacityRejection::HardLimit);
        }
        state.current_bytes = next_bytes;
        state.high_water_bytes = state.high_water_bytes.max(next_bytes);
        self.bytes = bytes;
        Ok(())
    }
}

#[cfg(any(test, feature = "sync-gate0-probe"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CapacityLayerSnapshot {
    hard_bytes: usize,
    hard_objects: usize,
    current_bytes: usize,
    current_objects: usize,
    high_water_bytes: usize,
    high_water_objects: usize,
}

#[cfg(any(test, feature = "sync-gate0-probe"))]
impl CapacityLayerSnapshot {
    pub(crate) fn hard_bytes(self) -> usize {
        self.hard_bytes
    }
    pub(crate) fn hard_objects(self) -> usize {
        self.hard_objects
    }
    pub(crate) fn current_bytes(self) -> usize {
        self.current_bytes
    }
    pub(crate) fn current_objects(self) -> usize {
        self.current_objects
    }
    pub(crate) fn high_water_bytes(self) -> usize {
        self.high_water_bytes
    }
    pub(crate) fn high_water_objects(self) -> usize {
        self.high_water_objects
    }
}

#[cfg(any(test, feature = "sync-gate0-probe"))]
macro_rules! restricted_snapshot {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) struct $name(CapacityLayerSnapshot);
        impl $name {
            pub(in crate::music_player::sendspin_adapter) fn from_owner(owner: &CapacityAccounting) -> Self {
                Self(owner.snapshot())
            }
            pub(crate) fn layer(self) -> CapacityLayerSnapshot {
                self.0
            }
        }
    };
}

#[cfg(any(test, feature = "sync-gate0-probe"))]
restricted_snapshot!(TransportCapacitySnapshot);
#[cfg(any(test, feature = "sync-gate0-probe"))]
restricted_snapshot!(InFlightBodyCapacitySnapshot);
#[cfg(any(test, feature = "sync-gate0-probe"))]
restricted_snapshot!(ConversionScratchCapacitySnapshot);

#[cfg(any(test, feature = "sync-gate0-probe"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CapacityEvidenceDto {
    transport: CapacityLayerSnapshot,
    body: CapacityLayerSnapshot,
    scratch: CapacityLayerSnapshot,
    renderer: RendererCapacitySnapshot,
}

#[cfg(any(test, feature = "sync-gate0-probe"))]
impl CapacityEvidenceDto {
    pub(in crate::music_player::sendspin_adapter) fn from_snapshots(
        transport: TransportCapacitySnapshot,
        body: InFlightBodyCapacitySnapshot,
        scratch: ConversionScratchCapacitySnapshot,
        renderer: RendererCapacitySnapshot,
    ) -> Self {
        Self {
            transport: transport.layer(),
            body: body.layer(),
            scratch: scratch.layer(),
            renderer,
        }
    }
    pub(crate) fn transport(self) -> CapacityLayerSnapshot {
        self.transport
    }
    pub(crate) fn body(self) -> CapacityLayerSnapshot {
        self.body
    }
    pub(crate) fn scratch(self) -> CapacityLayerSnapshot {
        self.scratch
    }
    pub(crate) fn renderer(self) -> RendererCapacitySnapshot {
        self.renderer
    }
}

#[cfg(any(test, feature = "sync-gate0-probe"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CapacityCompositionError {
    InvalidSnapshot,
    Overflow,
}

#[cfg(any(test, feature = "sync-gate0-probe"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CapacityBudget {
    hard_bytes: usize,
    hard_objects: usize,
    current_bytes: usize,
    current_objects: usize,
    high_water_bytes: usize,
    high_water_objects: usize,
}

#[cfg(any(test, feature = "sync-gate0-probe"))]
impl CapacityBudget {
    pub(crate) fn compose(
        evidence: CapacityEvidenceDto,
        bytes_per_frame: usize,
    ) -> Result<Self, CapacityCompositionError> {
        let layers = [evidence.transport(), evidence.body(), evidence.scratch()];
        if layers.iter().any(|s| {
            s.current_bytes() > s.hard_bytes()
                || s.current_objects() > s.hard_objects()
                || s.high_water_bytes() > s.hard_bytes()
                || s.high_water_objects() > s.hard_objects()
        }) || evidence.renderer().current_frames() > evidence.renderer().hard_frames()
            || evidence.renderer().current_buffers() > evidence.renderer().hard_buffers()
            || evidence.renderer().high_water_frames() > evidence.renderer().hard_frames()
            || evidence.renderer().high_water_buffers() > evidence.renderer().hard_buffers()
        {
            return Err(CapacityCompositionError::InvalidSnapshot);
        }
        let renderer = evidence.renderer();
        let renderer_hard_bytes = renderer
            .hard_frames()
            .checked_mul(bytes_per_frame)
            .ok_or(CapacityCompositionError::Overflow)?;
        let renderer_current_bytes = renderer
            .current_frames()
            .checked_mul(bytes_per_frame)
            .ok_or(CapacityCompositionError::Overflow)?;
        let renderer_high_water_bytes = renderer
            .high_water_frames()
            .checked_mul(bytes_per_frame)
            .ok_or(CapacityCompositionError::Overflow)?;
        let sum = |values: &[usize]| {
            values.iter().try_fold(0usize, |a, b| {
                a.checked_add(*b).ok_or(CapacityCompositionError::Overflow)
            })
        };
        Ok(Self {
            hard_bytes: sum(&[
                layers[0].hard_bytes(),
                layers[1].hard_bytes(),
                layers[2].hard_bytes(),
                renderer_hard_bytes,
            ])?,
            hard_objects: sum(&[
                layers[0].hard_objects(),
                layers[1].hard_objects(),
                layers[2].hard_objects(),
                renderer.hard_buffers(),
            ])?,
            current_bytes: sum(&[
                layers[0].current_bytes(),
                layers[1].current_bytes(),
                layers[2].current_bytes(),
                renderer_current_bytes,
            ])?,
            current_objects: sum(&[
                layers[0].current_objects(),
                layers[1].current_objects(),
                layers[2].current_objects(),
                renderer.current_buffers(),
            ])?,
            high_water_bytes: sum(&[
                layers[0].high_water_bytes(),
                layers[1].high_water_bytes(),
                layers[2].high_water_bytes(),
                renderer_high_water_bytes,
            ])?,
            high_water_objects: sum(&[
                layers[0].high_water_objects(),
                layers[1].high_water_objects(),
                layers[2].high_water_objects(),
                renderer.high_water_buffers(),
            ])?,
        })
    }
    pub(crate) fn hard_bytes(self) -> usize {
        self.hard_bytes
    }
    pub(crate) fn hard_objects(self) -> usize {
        self.hard_objects
    }
    pub(crate) fn current_bytes(self) -> usize {
        self.current_bytes
    }
    pub(crate) fn current_objects(self) -> usize {
        self.current_objects
    }
    pub(crate) fn high_water_bytes(self) -> usize {
        self.high_water_bytes
    }
    pub(crate) fn high_water_objects(self) -> usize {
        self.high_water_objects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sendspin::audio::{RendererOwner, RendererQueueLimits};

    #[test]
    fn capacity_guard_releases_current_and_preserves_high_water() {
        let owner = CapacityAccounting::new(8, 2);
        let first = owner.try_reserve(5).unwrap();
        assert_eq!(owner.snapshot().current_bytes(), 5);
        assert!(matches!(owner.try_reserve(4), Err(CapacityRejection::HardLimit)));
        assert_eq!(owner.snapshot().current_bytes(), 5);
        drop(first);
        let snapshot = owner.snapshot();
        assert_eq!(snapshot.current_bytes(), 0);
        assert_eq!(snapshot.current_objects(), 0);
        assert_eq!(snapshot.high_water_bytes(), 5);
        assert_eq!(snapshot.high_water_objects(), 1);
    }

    #[test]
    fn capacity_checked_add_overflow_is_rejected_without_mutation() {
        let owner = CapacityAccounting::new(usize::MAX, 2);
        let _first = owner.try_reserve(1).unwrap();
        let before = owner.snapshot();
        assert!(matches!(
            owner.try_reserve(usize::MAX),
            Err(CapacityRejection::Overflow)
        ));
        assert_eq!(owner.snapshot(), before);
    }

    #[test]
    fn sync_gate0_integration_capacity_composes_simultaneous_bytes_and_objects_checked() {
        let ingress = crate::music_player::sendspin_adapter::synthetic_ingress::SyntheticIngressOwner::default();
        let scratch = CapacityAccounting::new(SCRATCH_HARD_BYTES, SCRATCH_HARD_OBJECTS);
        let renderer = RendererOwner::new(RendererQueueLimits::new(96_000, 64, 48_000).unwrap());
        let scope = renderer.mint_scope().unwrap();
        let evidence = CapacityEvidenceDto::from_snapshots(
            ingress.transport_snapshot(),
            ingress.body_snapshot(),
            ConversionScratchCapacitySnapshot::from_owner(&scratch),
            renderer.capacity(scope).unwrap(),
        );
        let budget = CapacityBudget::compose(evidence, 8).unwrap();
        assert_eq!(budget.hard_bytes(), 1_048_576 + 2_097_152 + 2_097_152 + 96_000 * 8);
        assert_eq!(budget.hard_objects(), 32 + 8 + 4 + 64);
        assert_eq!(budget.current_bytes(), 0);
        assert_eq!(budget.current_objects(), 0);
        assert_eq!(budget.high_water_bytes(), 0);
        assert_eq!(budget.high_water_objects(), 0);
        assert_eq!(
            CapacityBudget::compose(evidence, usize::MAX),
            Err(CapacityCompositionError::Overflow)
        );
    }
}
