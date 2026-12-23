//! One bounded mapping from replay-relative Instant to perf's CLOCK_MONOTONIC.
use std::{path::Path, time::Instant};

pub(super) fn save(begin: Instant, path: &Path) {
    #[cfg(target_os = "linux")]
    {
        let before = Instant::now();
        let mut value = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: a valid writable timespec and a Linux clock ID; no retained pointer.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut value) } != 0 {
            tracing::warn!("Unable to map perf clock to replay time");
            return;
        }
        let after = Instant::now();
        let relative = |now: Instant| {
            if now >= begin {
                now.duration_since(begin).as_secs_f64() * 1000.0
            } else {
                -begin.duration_since(now).as_secs_f64() * 1000.0
            }
        };
        let ns = value.tv_sec as u64 * 1_000_000_000 + value.tv_nsec as u64;
        super::scroll::save(
            &path.with_file_name("profile-clock.json"),
            &serde_json::json!({
                "clock":"CLOCK_MONOTONIC", "monotonic_ns":ns.to_string(),
                "relative_before_ms":relative(before), "relative_after_ms":relative(after),
                "uncertainty_ms":after.duration_since(before).as_secs_f64()*1000.0,
            }),
            "clock",
        );
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (begin, path);
}
