//! A global Core Audio tap takes over the original sound only while a Zone is rendering.
use anyhow::Result;
use cpal::{self, platform::SystemOutputTap, traits::DeviceTrait};

use super::{InputCancellation, LiveFeed, NativeCaptureError, Registered, cpal_input};

pub(super) fn run(feed: &LiveFeed, stop: &InputCancellation, ready: Registered) -> Result<()> {
    capture(feed, stop, ready).map_err(
        |error| match error.downcast_ref::<cpal::Error>().map(cpal::Error::kind) {
            Some(cpal::ErrorKind::PermissionDenied) => error.context(NativeCaptureError::Permission),
            Some(cpal::ErrorKind::UnsupportedOperation) => error.context(NativeCaptureError::Unsupported),
            _ => error,
        },
    )
}

fn capture(feed: &LiveFeed, stop: &InputCancellation, ready: Registered) -> Result<()> {
    let tap = SystemOutputTap::open()?;
    let input = tap.input_device();
    let config = input.default_input_config()?;
    let mut outputs = feed.observe_presentation();
    let route = async {
        let mut muted = false;
        loop {
            let playing = *outputs.borrow_and_update() > 0;
            if playing != muted {
                tap.set_original_output_muted(playing)?;
                muted = playing;
            }
            outputs.changed().await?;
        }
    };
    cpal_input::capture(input, config, feed, stop, ready, route)
}
