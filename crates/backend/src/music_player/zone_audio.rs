//! Zone-local audio processing. Business requests and output membership stay in Zone.

use std::sync::Arc;

use lianyin_share::structs::{request::PlaybackSourceOutcome, sync_types::SyncSampleFormat};
use uuid::Uuid;

use super::audio_input::buffered::{BufferedInput, InputRead, InputTime};
pub(crate) mod latency;
pub(crate) mod timeline;
use super::pcm_processing::PcmMixer;

pub(crate) use lianyin_share::structs::audio_input::AudioInputPurpose as InputLane;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum InputEvent {
    Interrupted {
        id: Uuid,
        lane: InputLane,
        frame: u64,
    },
    Started {
        id: Uuid,
        lane: InputLane,
        frame: u64,
    },
    Finished {
        id: Uuid,
        lane: InputLane,
        last_frame: Option<u64>,
        input_frames: u64,
        outcome: PlaybackSourceOutcome,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct InputSpan {
    pub(crate) id: Uuid,
    pub(crate) frame: u64,
    pub(crate) input_frame: u64,
    pub(crate) frames: u64,
    pub(crate) time: InputTime,
    pub(crate) clock: super::audio_input::timed::SourceClock,
}

pub(crate) struct RenderedAudio {
    pub(crate) samples: Vec<f32>,
    pub(crate) events: Vec<InputEvent>,
    pub(crate) source_times: Vec<InputSpan>,
    pub(crate) pending: bool,
}

/// One ready native block, or a processed fragment ending at an input boundary.
pub(crate) struct RenderedBlock {
    pub(crate) samples: Arc<[f32]>,
    pub(crate) events: Vec<InputEvent>,
    pub(crate) source_times: Vec<InputSpan>,
    pub(crate) pending: bool,
}

struct Lane {
    id: Uuid,
    input: BufferedInput,
    last_frame: Option<u64>,
    consumed_frames: u64,
}

/// Only a mix made entirely of files can read ahead. An overlay still
/// constrains how early the background can be committed to the mix.
#[derive(Clone, Copy)]
pub(crate) enum FileMix {
    Background,
    WithOverlay,
}

pub(crate) struct ZoneAudioMixer {
    format: SyncSampleFormat,
    background: Option<Lane>,
    overlay: Option<Lane>,
    frame: u64,
    duck_gain: f32,
    enabled: bool,
}

impl ZoneAudioMixer {
    pub(crate) fn new(format: SyncSampleFormat) -> Self {
        Self {
            format,
            background: None,
            overlay: None,
            frame: 0,
            duck_gain: 0.25,
            enabled: false,
        }
    }

    pub(crate) fn set_presenting(&mut self, playing: bool) {
        for lane in self.background.iter_mut().chain(&mut self.overlay) {
            lane.input.set_presenting(playing);
        }
    }

    pub(crate) fn format(&self) -> SyncSampleFormat {
        self.format
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub(crate) fn set_duck_gain(&mut self, gain: f32) {
        if gain.is_finite() {
            self.duck_gain = gain.clamp(0.0, 1.0);
        }
    }

    pub(crate) fn install(&mut self, lane: InputLane, id: Uuid, input: BufferedInput) -> Option<InputEvent> {
        assert_eq!(input.format(), self.format, "inputs are adapted before installation");
        if lane == InputLane::Overlay {
            self.enabled = true;
        }
        let slot = self.lane_mut(lane);
        let previous = slot.replace(Lane {
            id,
            input,
            last_frame: None,
            consumed_frames: 0,
        });
        previous.map(|old| InputEvent::Finished {
            id: old.id,
            lane,
            last_frame: old.last_frame,
            input_frames: old.consumed_frames,
            outcome: PlaybackSourceOutcome::Cancelled,
        })
    }

    pub(crate) fn remove(&mut self, lane: InputLane, id: Uuid) -> Option<InputEvent> {
        let slot = self.lane_mut(lane);
        if slot.as_ref().is_none_or(|current| current.id != id) {
            return None;
        }
        slot.take().map(|old| InputEvent::Finished {
            id: old.id,
            lane,
            last_frame: old.last_frame,
            input_frames: old.consumed_frames,
            outcome: PlaybackSourceOutcome::Cancelled,
        })
    }

    fn lane_mut(&mut self, lane: InputLane) -> &mut Option<Lane> {
        match lane {
            InputLane::Background => &mut self.background,
            InputLane::Overlay => &mut self.overlay,
        }
    }

    pub(crate) fn has_inputs(&self) -> bool {
        self.background.is_some() || self.overlay.is_some()
    }

    pub(crate) fn file_mix(&self) -> Option<FileMix> {
        if self
            .background
            .iter()
            .chain(&self.overlay)
            .any(|lane| !lane.input.can_read_ahead)
        {
            return None;
        }
        if self.overlay.is_some() {
            Some(FileMix::WithOverlay)
        } else {
            self.background.as_ref().map(|_| FileMix::Background)
        }
    }

    pub(crate) fn prepared_origins(&self) -> Vec<(InputTime, super::audio_input::timed::SourceClock)> {
        self.background
            .iter()
            .chain(&self.overlay)
            .map(|lane| (lane.input.prepared_time(), lane.input.clock.clone()))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn input_position_frames(&self, lane: InputLane) -> Option<u64> {
        let lane = match lane {
            InputLane::Background => &self.background,
            InputLane::Overlay => &self.overlay,
        };
        lane.as_ref().map(|lane| lane.consumed_frames)
    }

    /// Deliver the first ready block immediately, including short source tails.
    /// Only processed fragments or a requested prefix need new sample storage.
    pub(crate) fn render_block(&mut self, pcm: &mut PcmMixer, max_frames: usize) -> anyhow::Result<RenderedBlock> {
        let mut metadata = RenderedAudio {
            samples: Vec::new(),
            events: Vec::new(),
            source_times: Vec::new(),
            pending: false,
        };
        if max_frames == 0 {
            return Ok(Self::shared_render(metadata));
        }
        let background = Self::poll_lane(&mut self.background, InputLane::Background, self.frame, &mut metadata);
        let overlay = Self::poll_lane(&mut self.overlay, InputLane::Overlay, self.frame, &mut metadata);
        let available = [background, overlay]
            .into_iter()
            .filter(|frames| *frames > 0)
            .min()
            .unwrap_or(0);
        if available == 0 {
            metadata.pending = self.has_inputs();
            return Ok(Self::shared_render(metadata));
        }
        let frames = available.min(max_frames);
        let target = self.gain_target(background > 0);
        if (background == 0) != (overlay == 0) && target == 1.0 && pcm.dry_ready() {
            let (slot, kind) = if background > 0 {
                (&mut self.background, InputLane::Background)
            } else {
                (&mut self.overlay, InputLane::Overlay)
            };
            let lane = slot.as_mut().expect("a ready lane is installed");
            let block = lane.input.take_ready_block(frames).expect("poll retained ready PCM");
            Self::record_frames(lane, kind, self.frame, frames, block.time, &mut metadata);
            self.frame += frames as u64;
            return Ok(RenderedBlock {
                samples: block.samples,
                events: metadata.events,
                source_times: metadata.source_times,
                pending: false,
            });
        }
        let mut rendered = self.render(pcm, frames)?;
        metadata.events.append(&mut rendered.events);
        rendered.events = metadata.events;
        Ok(Self::shared_render(rendered))
    }

    /// Advance the output clock without consuming any input. Only the
    /// continuous publisher needs this; sparse file overlays use their cursor.
    pub(crate) fn bridge_gap(&mut self, pcm: &mut PcmMixer, frames: usize) -> anyhow::Result<Arc<[f32]>> {
        let silence = vec![0.; frames * usize::from(self.format.channels)].into();
        let samples = pcm.mix_shared(silence, None, 1.0)?;
        self.frame += frames as u64;
        Ok(samples)
    }

    fn shared_render(rendered: RenderedAudio) -> RenderedBlock {
        RenderedBlock {
            samples: rendered.samples.into(),
            events: rendered.events,
            source_times: rendered.source_times,
            pending: rendered.pending,
        }
    }

    fn gain_target(&self, has_background: bool) -> f32 {
        // Ducking applies only to actual background frames. An overlay on its
        // own keeps unity; existing DSP envelopes still recover before bypass.
        if has_background
            && self.enabled
            && self.overlay.as_ref().is_some_and(|lane| {
                lane.last_frame
                    .is_some_and(|last| self.frame.saturating_sub(last) < u64::from(self.format.rate_hz()) / 5)
            })
        {
            self.duck_gain
        } else {
            1.0
        }
    }

    fn poll_lane(slot: &mut Option<Lane>, kind: InputLane, frame: u64, rendered: &mut RenderedAudio) -> usize {
        let Some(lane) = slot else {
            return 0;
        };
        match lane.input.poll_frame() {
            InputRead::Frame(_) => lane.input.available_frames(),
            InputRead::Pending => 0,
            InputRead::Discontinuity => {
                rendered.events.push(InputEvent::Interrupted {
                    id: lane.id,
                    lane: kind,
                    frame,
                });
                0
            }
            InputRead::End(outcome) => {
                rendered.events.push(InputEvent::Finished {
                    id: lane.id,
                    lane: kind,
                    last_frame: lane.last_frame,
                    input_frames: lane.consumed_frames,
                    outcome,
                });
                slot.take();
                0
            }
        }
    }

    fn render(&mut self, pcm: &mut PcmMixer, frames: usize) -> anyhow::Result<RenderedAudio> {
        let channels = usize::from(self.format.channels);
        let mut rendered = RenderedAudio {
            samples: Vec::with_capacity(frames * channels),
            events: Vec::new(),
            source_times: Vec::new(),
            pending: false,
        };
        let mut background = vec![0.0; channels];
        let mut overlay = vec![0.0; channels];
        let mut background_segment = Vec::with_capacity(frames * channels);
        let mut overlay_segment = Vec::with_capacity(frames * channels);
        let mut target = 1.0;
        let mut segment_has_overlay = false;
        for _ in 0..frames {
            background.fill(0.0);
            overlay.fill(0.0);
            let has_background = Self::read_lane(
                &mut self.background,
                InputLane::Background,
                self.frame,
                &mut background,
                &mut rendered,
            );
            let has_overlay = Self::read_lane(
                &mut self.overlay,
                InputLane::Overlay,
                self.frame,
                &mut overlay,
                &mut rendered,
            );
            if !has_background && !has_overlay && (!self.has_inputs() || !self.enabled) {
                rendered.pending = self.has_inputs();
                break;
            }
            if self.enabled {
                // Bridge short gaps, then release the background after 200 ms.
                let next_target = self.gain_target(has_background);
                if target != next_target && !background_segment.is_empty() {
                    pcm.append(
                        &background_segment,
                        segment_has_overlay.then_some(overlay_segment.as_slice()),
                        target,
                        &mut rendered.samples,
                    )?;
                    background_segment.clear();
                    overlay_segment.clear();
                    segment_has_overlay = false;
                }
                target = next_target;
                segment_has_overlay |= has_overlay;
                background_segment.extend_from_slice(&background);
                overlay_segment.extend_from_slice(&overlay);
            } else {
                rendered.samples.extend_from_slice(&background);
            }
            self.frame += 1;
        }
        pcm.append(
            &background_segment,
            segment_has_overlay.then_some(overlay_segment.as_slice()),
            target,
            &mut rendered.samples,
        )?;
        Ok(rendered)
    }

    fn record_frames(
        lane: &mut Lane,
        kind: InputLane,
        frame: u64,
        frames: usize,
        time: InputTime,
        rendered: &mut RenderedAudio,
    ) {
        if lane.last_frame.is_none() {
            rendered.events.push(InputEvent::Started {
                id: lane.id,
                lane: kind,
                frame,
            });
        }
        lane.last_frame = Some(frame + frames as u64);
        let previous = rendered.source_times.iter_mut().rev().take(2).find(|span| {
            span.id == lane.id
                && span.frame + span.frames == frame
                && span.input_frame + span.frames == lane.consumed_frames
                && span.time.advanced(span.frames as usize, lane.input.format().rate_hz()) == time
        });
        if let Some(previous) = previous {
            previous.frames += frames as u64;
        } else {
            rendered.source_times.push(InputSpan {
                id: lane.id,
                frame,
                input_frame: lane.consumed_frames,
                frames: frames as u64,
                time,
                clock: lane.input.clock.clone(),
            });
        }
        lane.consumed_frames += frames as u64;
    }

    fn read_lane(
        slot: &mut Option<Lane>,
        kind: InputLane,
        frame: u64,
        samples: &mut [f32],
        rendered: &mut RenderedAudio,
    ) -> bool {
        let Some(lane) = slot else {
            return false;
        };
        match lane.input.read_frame(samples) {
            InputRead::Frame(time) => {
                Self::record_frames(lane, kind, frame, 1, time, rendered);
                true
            }
            InputRead::Pending => false,
            InputRead::Discontinuity => {
                rendered.events.push(InputEvent::Interrupted {
                    id: lane.id,
                    lane: kind,
                    frame,
                });
                false
            }
            InputRead::End(outcome) => {
                rendered.events.push(InputEvent::Finished {
                    id: lane.id,
                    lane: kind,
                    last_frame: lane.last_frame,
                    input_frames: lane.consumed_frames,
                    outcome,
                });
                slot.take();
                false
            }
        }
    }
}

#[cfg(test)]
mod tests;
