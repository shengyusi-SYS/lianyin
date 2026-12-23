// Modified by 涟音LianYin (see LIANYIN-PATCH.md).
//! AVAudioSession durations remain in time units even when RemoteIO converts rates.

use objc2_avf_audio::AVAudioSession;

use crate::SampleRate;

pub(super) fn buffer_frames(stream_rate: SampleRate) -> usize {
    // SAFETY: the session singleton's properties may be queried off the audio thread.
    let duration = unsafe { AVAudioSession::sharedInstance().IOBufferDuration() };
    (duration * f64::from(stream_rate)).round() as usize
}

pub(super) fn latency_nanos(is_input: bool) -> u64 {
    // Keep the hardware latency in seconds; dividing hardware frames by the client
    // rate gives the wrong timestamp whenever the Audio Unit resamples the stream.
    // SAFETY: called during stream setup or a session notification, not in a callback.
    let seconds = unsafe {
        let session = AVAudioSession::sharedInstance();
        session.IOBufferDuration()
            + if is_input {
                session.inputLatency()
            } else {
                session.outputLatency()
            }
    };
    (seconds * 1_000_000_000.0).round() as u64
}
