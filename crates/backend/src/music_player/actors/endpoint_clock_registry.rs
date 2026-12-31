#![allow(dead_code)]

use lianyin_share::EndpointId;
use lianyin_share::structs::clock::{ClockQuality, EndpointClockBinding};
use lianyin_share::structs::player_state::DeviceId;
use ractor::{ActorRef, RpcReplyPort};
use sendspin::sync::{ClockHealthSnapshot, ClockQuality as SendspinClockQuality};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::watch;

use crate::music_player::sendspin_adapter::clock::{ClockCapabilityError, EndpointClockCapability};
use crate::music_player::types::DeviceManagerMessage;

#[cfg(not(feature = "local-preview"))]
mod runtime;
#[cfg(not(feature = "local-preview"))]
pub use runtime::{EndpointClockRegistry, EndpointClockRegistryArguments};
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use runtime::{drive_recovered_clock_probe_for_test, reply_clock_session_missing_for_test};

#[derive(Clone, Debug)]
pub struct EndpointClockSessionCapability {
    endpoint_id: EndpointId,
    clock: EndpointClockCapability,
}

impl EndpointClockSessionCapability {
    fn new(endpoint_id: EndpointId, clock: EndpointClockCapability) -> Self {
        Self { endpoint_id, clock }
    }

    #[cfg(test)]
    pub(crate) fn for_test(endpoint_id: EndpointId, clock: EndpointClockCapability) -> Self {
        Self::new(endpoint_id, clock)
    }

    pub(crate) fn endpoint_id(&self) -> EndpointId {
        self.endpoint_id
    }

    pub(crate) fn health(&self) -> Result<ClockHealthSnapshot, ClockCapabilityError> {
        self.clock.health()
    }

    pub(crate) fn is_current(&self) -> bool {
        self.clock.validate().is_ok()
    }

    pub(crate) fn clock_quality(&self) -> ClockQuality {
        self.health()
            .map_or(ClockQuality::Stale, |health| map_clock_quality(&health))
    }

    pub(crate) fn is_ready_for_precise_sync(&self) -> bool {
        self.health()
            .is_ok_and(|health| health.synchronized && health.settled && !health.stale)
    }

    pub(crate) fn server_now_usec(&self) -> Option<i64> {
        self.clock.zone_now_us().ok().flatten()
    }

    pub(crate) fn clock_sync(
        &self,
    ) -> Result<Arc<parking_lot::Mutex<sendspin::sync::ClockSync>>, ClockCapabilityError> {
        self.clock.clock_sync()
    }

    pub(crate) fn clock_capability(&self) -> EndpointClockCapability {
        self.clock.clone()
    }
}

fn map_clock_quality(health: &ClockHealthSnapshot) -> ClockQuality {
    if health.stale || !health.synchronized {
        return ClockQuality::Stale;
    }
    match health.quality {
        SendspinClockQuality::Good => ClockQuality::Excellent,
        SendspinClockQuality::Degraded => ClockQuality::Good,
        SendspinClockQuality::Lost => ClockQuality::Poor,
    }
}

/// One receiver per live source subscription. The registry retires its clock after the last user leaves.
pub(crate) type AudioSourceClock = tokio::sync::watch::Receiver<Option<EndpointClockSessionCapability>>;

pub struct RendererClockWait {
    capability: EndpointClockSessionCapability,
    readiness: watch::Receiver<bool>,
}

impl RendererClockWait {
    pub(crate) fn new(capability: EndpointClockSessionCapability, readiness: watch::Receiver<bool>) -> Self {
        Self { capability, readiness }
    }

    pub(crate) async fn wait(mut self) -> Option<EndpointClockSessionCapability> {
        loop {
            self.readiness.wait_for(|ready| *ready).await.ok()?;
            self.readiness.has_changed().ok()?;
            if self.capability.is_ready_for_precise_sync() {
                return Some(self.capability);
            }
            // Readiness can expire between the registry publication and this
            // task's wake. Wait for the next health publication or invalidation.
            self.readiness.changed().await.ok()?;
        }
    }
}

pub enum EndpointClockRegistryMessage {
    AcquireSourceClock {
        endpoint_id: EndpointId,
        reply: RpcReplyPort<Option<AudioSourceClock>>,
    },
    SetDeviceManager {
        device_manager: ActorRef<DeviceManagerMessage>,
    },
    UpsertBinding {
        binding: EndpointClockBinding,
    },
    EnsureBindingMember {
        endpoint_id: EndpointId,
        device_id: DeviceId,
        session_id: String,
        reply: RpcReplyPort<Option<RendererClockWait>>,
    },
    RemoveRendererSession {
        endpoint_id: EndpointId,
        session_id: String,
        reply: RpcReplyPort<()>,
    },
    #[cfg(test)]
    WatchRendererClock {
        endpoint_id: EndpointId,
        device_id: DeviceId,
        reply: RpcReplyPort<Option<RendererClockWait>>,
    },
    #[cfg(test)]
    EnsureRendererClock {
        endpoint_id: EndpointId,
        reply: RpcReplyPort<Option<EndpointClockSessionCapability>>,
    },
    RemoveMember {
        endpoint_id: EndpointId,
        device_id: DeviceId,
        reply: Option<RpcReplyPort<EndpointClockMemberRemovalAck>>,
    },
    GetBinding {
        endpoint_id: EndpointId,
        reply: RpcReplyPort<Option<EndpointClockBinding>>,
    },
    ProbeTick,
    GetAllClockQualities {
        reply: RpcReplyPort<HashMap<EndpointId, ClockQuality>>,
    },
    ResetEndpointClockIfStale {
        endpoint_id: EndpointId,
        reply: RpcReplyPort<bool>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndpointClockMemberRemovalAck {
    pub target_absent: bool,
    pub remaining_member_count: usize,
}
