//! Process-wide iOS audio session access. CPAL owns the actual output streams.
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

use anyhow::{Result, anyhow};
use objc2::rc::autoreleasepool;
use objc2_avf_audio::{AVAudioSession, AVAudioSessionCategoryPlayback};

static SESSION_ACCESS: Mutex<()> = Mutex::new(());
// Even revisions are available; odd revisions are interrupted. A new Began
// advances the revision even if an earlier activation is still completing.
static SESSION_REVISION: AtomicU64 = AtomicU64::new(0);

mod events;
pub use events::{AudioSessionEvent, SessionObservers};

#[derive(Clone, Copy, Debug)]
pub struct SessionAvailability {
    pub revision: u64,
    pub available: bool,
}

fn availability(revision: u64) -> SessionAvailability {
    SessionAvailability {
        revision,
        available: revision % 2 == 0,
    }
}

fn interrupted() -> SessionAvailability {
    let previous = SESSION_REVISION
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |revision| {
            Some(revision.saturating_add(2) | 1)
        })
        .unwrap();
    availability(previous.saturating_add(2) | 1)
}

pub fn current_availability() -> SessionAvailability {
    availability(SESSION_REVISION.load(Ordering::Acquire))
}

/// Called by the output owner before opening an output, never from a callback.
#[tracing::instrument(skip_all)]
pub fn activate_playback() -> Result<()> {
    let _guard = SESSION_ACCESS
        .lock()
        .map_err(|_| anyhow!("iOS audio session lock poisoned"))?;
    if !current_availability().available {
        anyhow::bail!("iOS audio session is interrupted");
    }
    configure_and_activate()
}

/// Ended may never arrive on older iOS. Foreground return and explicit system
/// Play can also probe activation. Success restores admission, never playback intent.
pub fn try_restore(expected_revision: u64) -> Result<SessionAvailability> {
    let _guard = SESSION_ACCESS
        .lock()
        .map_err(|_| anyhow!("iOS audio session lock poisoned"))?;
    let revision = SESSION_REVISION.load(Ordering::Acquire);
    if revision != expected_revision || availability(revision).available {
        return Ok(availability(revision));
    }
    configure_and_activate()?;
    let restored = revision
        .checked_add(1)
        .ok_or_else(|| anyhow!("iOS audio session revision exhausted"))?;
    SESSION_REVISION
        .compare_exchange(revision, restored, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| anyhow!("iOS audio session was interrupted again during activation"))?;
    Ok(availability(restored))
}

fn configure_and_activate() -> Result<()> {
    autoreleasepool(|_| {
        // SAFETY: AVAudioSession's singleton is usable off the main thread;
        // all application configuration is serialized here, with typed bindings.
        unsafe {
            let session = AVAudioSession::sharedInstance();
            let category =
                AVAudioSessionCategoryPlayback.ok_or_else(|| anyhow!("iOS playback category unavailable"))?;
            session
                .setCategory_error(category)
                .map_err(|error| anyhow!("configure iOS playback session: {error}"))?;
            session
                .setActive_error(true)
                .map_err(|error| anyhow!("activate iOS playback session: {error}"))
        }
    })
}

pub(crate) fn output_volume() -> Result<f32> {
    let _guard = SESSION_ACCESS
        .lock()
        .map_err(|_| anyhow!("iOS audio session lock poisoned"))?;
    autoreleasepool(|_| {
        // SAFETY: typed bindings preserve the floating-point Objective-C ABI.
        Ok(unsafe { AVAudioSession::sharedInstance().outputVolume() })
    })
}
