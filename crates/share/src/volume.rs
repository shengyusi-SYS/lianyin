//! Shared GUI and CLI volume scale conversion.
//!
//! The backend and persisted Zone state use linear gain. User controls expose a
//! percentage on a cubic scale so the lower volume range is easier to adjust.

/// Convert a UI percentage into the linear gain used by playback.
pub fn percent_to_gain(percent: f32) -> f32 {
    let normalized = percent.clamp(0.0, 100.0) / 100.0;
    normalized.powi(3)
}

/// Convert a linear playback gain into the UI percentage.
///
/// The returned value is intentionally not rounded so slider state retains
/// the full inverse-mapped position. Callers round only the visible label.
pub fn gain_to_percent(gain: f32) -> f32 {
    gain.clamp(0.0, 1.0).cbrt() * 100.0
}

#[cfg(test)]
mod tests {
    use super::{gain_to_percent, percent_to_gain};

    #[test]
    fn percent_to_gain_matches_decided_curve() {
        let cases = [(0.0, 0.0), (10.0, 0.001), (25.0, 0.015625), (50.0, 0.125), (100.0, 1.0)];

        for (percent, expected_gain) in cases {
            assert!((percent_to_gain(percent) - expected_gain).abs() < 1e-6);
        }
    }

    #[test]
    fn gain_to_percent_clamps_endpoints_and_roundtrips() {
        assert_eq!(percent_to_gain(-1.0), 0.0);
        assert_eq!(percent_to_gain(101.0), 1.0);
        assert_eq!(gain_to_percent(-1.0), 0.0);
        assert_eq!(gain_to_percent(2.0), 100.0);

        for percent in [0.0, 10.0, 25.0, 37.25, 50.0, 100.0] {
            let roundtrip = gain_to_percent(percent_to_gain(percent));
            assert!((roundtrip - percent).abs() < 1e-4);
        }
    }

    #[test]
    fn percent_to_gain_is_monotonic() {
        let mut previous = percent_to_gain(0.0);
        for percent in [1.0, 10.0, 25.0, 50.0, 75.0, 100.0] {
            let current = percent_to_gain(percent);
            assert!(current >= previous);
            previous = current;
        }
    }
}
