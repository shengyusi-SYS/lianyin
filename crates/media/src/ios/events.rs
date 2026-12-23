//! Session-wide facts. CPAL still owns route-invalidated and media-services stream errors.
use std::{ptr::NonNull, sync::Arc};

use block2::RcBlock;
use objc2::{
    rc::Retained,
    runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
};
use objc2_avf_audio::{
    AVAudioSessionInterruptionNotification, AVAudioSessionInterruptionReason, AVAudioSessionInterruptionReasonKey,
    AVAudioSessionInterruptionType, AVAudioSessionInterruptionTypeKey, AVAudioSessionRouteChangeNotification,
    AVAudioSessionRouteChangeReason, AVAudioSessionRouteChangeReasonKey,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNumber, NSString};

use super::{SessionAvailability, interrupted};

#[derive(Clone, Copy, Debug)]
pub enum AudioSessionEvent {
    Interrupted {
        observation: SessionAvailability,
        was_suspended: bool,
    },
    Ended,
    RouteChanged {
        headphones_disconnected: bool,
    },
}

pub struct SessionObservers {
    tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

impl SessionObservers {
    pub fn new(callback: Arc<dyn Fn(AudioSessionEvent) + Send + Sync>) -> Self {
        let center = NSNotificationCenter::defaultCenter();
        let mut tokens = Vec::new();
        let interruption = callback.clone();
        let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
            // SAFETY: NSNotificationCenter owns the notification for the duration of the callback.
            let notification = unsafe { notification.as_ref() };
            let kind = unsafe { number(notification, AVAudioSessionInterruptionTypeKey) };
            match kind.map(AVAudioSessionInterruptionType) {
                Some(AVAudioSessionInterruptionType::Began) => {
                    let (reason, was_suspended) = interruption_reason(notification);
                    let observation = interrupted();
                    tracing::info!(
                        ?reason,
                        was_suspended,
                        revision = observation.revision,
                        "iOS audio interruption began"
                    );
                    interruption(AudioSessionEvent::Interrupted {
                        observation,
                        was_suspended,
                    });
                }
                Some(AVAudioSessionInterruptionType::Ended) => interruption(AudioSessionEvent::Ended),
                _ => {}
            }
        });
        // SAFETY: typed blocks match NSNotificationCenter's callback ABI. No native handle
        // crosses the callback; the sink only schedules backend work.
        unsafe {
            if let Some(name) = AVAudioSessionInterruptionNotification {
                tokens.push(center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block));
            }
        }
        let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
            let reason = unsafe { number(notification.as_ref(), AVAudioSessionRouteChangeReasonKey) };
            // CPAL invalidates affected live streams; this notification also
            // refreshes the device snapshot when no stream currently exists.
            callback(AudioSessionEvent::RouteChanged {
                headphones_disconnected: reason == Some(AVAudioSessionRouteChangeReason::OldDeviceUnavailable.0),
            });
        });
        unsafe {
            if let Some(name) = AVAudioSessionRouteChangeNotification {
                tokens.push(center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block));
            }
        }
        Self { tokens }
    }
}

// Older iOS versions can mark a notification deferred until the app resumes.
#[allow(deprecated)]
fn interruption_reason(notification: &NSNotification) -> (Option<usize>, bool) {
    use objc2_avf_audio::AVAudioSessionInterruptionWasSuspendedKey;

    let reason = unsafe { number(notification, AVAudioSessionInterruptionReasonKey) };
    let was_suspended = reason == Some(AVAudioSessionInterruptionReason::AppWasSuspended.0)
        || unsafe { number(notification, AVAudioSessionInterruptionWasSuspendedKey) } == Some(1);
    (reason, was_suspended)
}

unsafe fn number(notification: &NSNotification, key: Option<&NSString>) -> Option<usize> {
    let info = notification.userInfo()?;
    // These documented audio-session userInfo keys are NSString and NSNumber.
    let info = unsafe { info.cast_unchecked::<NSString, AnyObject>() };
    Some(
        info.objectForKey(key?)?
            .downcast_ref::<NSNumber>()?
            .unsignedIntegerValue(),
    )
}

impl Drop for SessionObservers {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        for token in &self.tokens {
            unsafe {
                center.removeObserver(AsRef::<AnyObject>::as_ref(&**token));
            }
        }
    }
}
