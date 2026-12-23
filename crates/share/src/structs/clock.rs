use serde::{Deserialize, Serialize};

use crate::EndpointId;

use super::player_state::DeviceId;

pub type Generation = u64;
pub type StreamId = uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClockQuality {
    Excellent,
    Good,
    Poor,
    #[default]
    Stale,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockSample {
    pub remote_received_monotonic_us: i64,
    pub remote_sent_monotonic_us: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointClockBinding {
    pub endpoint_id: EndpointId,
    pub member_device_ids: Vec<DeviceId>,
}

#[cfg(test)]
mod tests {
    // EndpointClockBinding 测试在 endpoint_clock_registry.rs 中
}
