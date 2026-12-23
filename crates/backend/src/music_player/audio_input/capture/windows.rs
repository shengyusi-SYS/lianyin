//! WASAPI loopback on the virtual output used for system audio capture.
use anyhow::{Result, ensure};
use cpal::{
    self,
    traits::{DeviceTrait, HostTrait},
};
use parking_lot::Mutex;

use super::{InputCancellation, LiveFeed, NativeCaptureError, Registered, cpal_input};

const STEAM_OUTPUT: &str = "Steam Streaming Speakers";
const VB_CABLE_DRIVER: &str = "VB-Audio Virtual Cable";
const VB_CABLE_OUTPUT: &str = "CABLE Input";
static CAPTURE_OUTPUT_ID: Mutex<Option<String>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum VirtualOutput {
    Steam,
    VbCable,
}

fn virtual_output(description: &cpal::DeviceDescription) -> Option<VirtualOutput> {
    let name = description.name();
    let driver = description.driver().unwrap_or_default();
    if driver.eq_ignore_ascii_case(STEAM_OUTPUT) || name.eq_ignore_ascii_case(STEAM_OUTPUT) {
        Some(VirtualOutput::Steam)
    } else if name.eq_ignore_ascii_case("CABLE Input (VB-Audio Virtual Cable)")
        || (driver.eq_ignore_ascii_case(VB_CABLE_DRIVER)
            && (name.eq_ignore_ascii_case(VB_CABLE_OUTPUT)
                || name
                    .split_once(" (")
                    .is_some_and(|(label, _)| label.eq_ignore_ascii_case(VB_CABLE_OUTPUT))))
    {
        Some(VirtualOutput::VbCable)
    } else {
        None
    }
}

pub(crate) fn is_capture_output(id: &str, _: &cpal::DeviceDescription) -> bool {
    CAPTURE_OUTPUT_ID.lock().as_deref() == Some(id)
}

pub(crate) fn virtual_render_endpoint() -> Result<cpal::Device> {
    let host = cpal::host_from_id(cpal::HostId::Wasapi)?;
    let mut outputs: Vec<_> = host
        .output_devices()?
        .filter_map(|device| {
            let kind = virtual_output(&device.description().ok()?)?;
            Some((kind, device))
        })
        .collect();
    // Prefer an existing Steam setup when both drivers are installed.
    outputs.sort_by_key(|(kind, _)| *kind);
    let mut outputs = outputs.into_iter();
    let (kind, device) = outputs.next().ok_or(NativeCaptureError::VirtualOutput)?;
    ensure!(
        !outputs.next().is_some_and(|(next, _)| next == kind),
        "Enable one output for the virtual audio driver in Windows sound settings."
    );
    Ok(device)
}

pub(super) fn run(feed: &LiveFeed, stop: &InputCancellation, ready: Registered) -> Result<()> {
    let device = virtual_render_endpoint()?;
    let config = device.default_output_config()?;
    *CAPTURE_OUTPUT_ID.lock() = Some(device.id()?.to_string());
    let result = cpal_input::capture(&device, config, feed, stop, ready, std::future::pending());
    *CAPTURE_OUTPUT_ID.lock() = None;
    result
}
