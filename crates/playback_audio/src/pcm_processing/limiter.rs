// SPDX-License-Identifier: MIT OR Apache-2.0

use std::num::NonZeroU32;

// The soft knee and decoupled envelope follow Rodio's MIT/Apache-2.0
// src/source/limit.rs at a359d2ab697909ceac1c5825c3b7a9043858ed77.
// Keep its attack/release and use the same gain for all channels of a frame.
const THRESHOLD_DB: f32 = -1.0;
const KNEE_DB: f32 = 4.0;
const ATTACK_SEC: f32 = 0.005;
const RELEASE_SEC: f32 = 0.100;

#[derive(Default)]
struct Envelope {
    integrator: f32,
    peak: f32,
}

pub(super) struct LinkedLimiter {
    envelopes: Box<[Envelope]>,
    attack: f32,
    release: f32,
}

impl LinkedLimiter {
    pub(super) fn new(rate: NonZeroU32, channels: usize) -> Self {
        let coefficient = |seconds| f32::exp(-1.0 / (seconds * rate.get() as f32));
        Self {
            envelopes: (0..channels).map(|_| Envelope::default()).collect(),
            attack: coefficient(ATTACK_SEC),
            release: coefficient(RELEASE_SEC),
        }
    }

    pub(super) fn gain(&mut self, frame: impl Iterator<Item = f32>) -> f32 {
        let mut peak: f32 = 0.0;
        for (envelope, sample) in self.envelopes.iter_mut().zip(frame) {
            let level = (sample.abs() + f32::MIN_POSITIVE).log2() * std::f32::consts::LOG10_2 * 20.0;
            let excess = level - THRESHOLD_DB;
            let reduction = if 2.0 * excess < -KNEE_DB {
                0.0
            } else if 2.0 * excess <= KNEE_DB {
                let knee = 2.0 * excess + KNEE_DB;
                knee * knee / (8.0 * KNEE_DB)
            } else {
                excess
            };
            envelope.integrator = reduction.max(self.release * envelope.integrator + (1.0 - self.release) * reduction);
            envelope.peak = self.attack * envelope.peak + (1.0 - self.attack) * envelope.integrator;
            peak = peak.max(envelope.peak);
        }
        linear_gain(peak)
    }

    pub(super) fn is_unity(&self) -> bool {
        self.envelopes
            .iter()
            .all(|envelope| linear_gain(envelope.integrator.max(envelope.peak)) == 1.0)
    }
}

fn linear_gain(reduction_db: f32) -> f32 {
    2_f32.powf(-reduction_db * 0.05 * std::f32::consts::LOG2_10)
}
