use sendspin::audio::PlayerScope;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::music_player::types::RendererOutputScope;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CanonicalOutputIdentity {
    host_backend: String,
    device_id: String,
}

impl CanonicalOutputIdentity {
    pub(crate) fn from_authoritative_ids(host_backend: impl Into<String>, device_id: impl Into<String>) -> Self {
        Self {
            host_backend: host_backend.into(),
            device_id: device_id.into(),
        }
    }

    pub(crate) fn host_backend(&self) -> &str {
        &self.host_backend
    }

    pub(crate) fn device_id(&self) -> &str {
        &self.device_id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RouteGeneration(u64);

pub(crate) type SharedRouteGeneration = std::sync::Arc<std::sync::Mutex<RouteGeneration>>;

impl RouteGeneration {
    pub(crate) const INITIAL: Self = Self(1);

    pub(crate) fn get(self) -> u64 {
        self.0
    }

    pub(super) fn checked_next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OutputLeaseId(u64);

impl OutputLeaseId {
    pub(super) fn new(value: u64) -> Self {
        Self(value)
    }

    pub(crate) fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum OutputCallbackGateState {
    Preparing = 0,
    #[cfg(any(test, feature = "sync-gate0-probe"))]
    Current = 1,
    ClosedTerminal = 2,
}

#[derive(Clone)]
pub(crate) struct OutputCallbackGate {
    #[cfg_attr(
        not(any(test, feature = "sync-gate0-probe")),
        expect(dead_code, reason = "回调状态由探针读取")
    )]
    state: Arc<AtomicU8>,
}

pub(super) struct OutputCallbackGateOwner {
    state: Arc<AtomicU8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg(test)]
pub(crate) enum OutputCallbackGateError {
    #[error("output callback gate is stale")]
    Stale,
}

impl OutputCallbackGate {
    pub(super) fn new_preparing() -> (OutputCallbackGateOwner, Self) {
        let state = Arc::new(AtomicU8::new(OutputCallbackGateState::Preparing as u8));
        (
            OutputCallbackGateOwner {
                state: Arc::clone(&state),
            },
            Self { state },
        )
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    pub(crate) fn is_current(&self) -> bool {
        self.state.load(Ordering::Acquire) == OutputCallbackGateState::Current as u8
    }
}

impl OutputCallbackGateOwner {
    #[cfg(test)]
    pub(super) fn publish_current(&self) -> Result<(), OutputCallbackGateError> {
        self.state
            .compare_exchange(
                OutputCallbackGateState::Preparing as u8,
                OutputCallbackGateState::Current as u8,
                Ordering::Release,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| OutputCallbackGateError::Stale)
    }

    pub(super) fn close_terminal(&self) {
        self.state
            .swap(OutputCallbackGateState::ClosedTerminal as u8, Ordering::AcqRel);
    }
}

#[derive(Clone)]
pub(crate) struct RendererBinding {
    route_incarnation_id: uuid::Uuid,
    player_scope: PlayerScope,
    output_scope: Option<RendererOutputScope>,
    identity: CanonicalOutputIdentity,
    generation: RouteGeneration,
    lease_id: OutputLeaseId,
    #[cfg_attr(
        not(any(test, feature = "sync-gate0-probe")),
        expect(dead_code, reason = "回调状态由探针读取")
    )]
    callback_gate: OutputCallbackGate,
}

impl std::fmt::Debug for RendererBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RendererBinding")
            .field("player_scope", &self.player_scope)
            .field("output_scope", &self.output_scope)
            .field("identity", &self.identity)
            .field("generation", &self.generation)
            .field("lease_id", &self.lease_id)
            .finish()
    }
}

impl PartialEq for RendererBinding {
    fn eq(&self, other: &Self) -> bool {
        self.player_scope == other.player_scope
            && self.output_scope == other.output_scope
            && self.identity == other.identity
            && self.generation == other.generation
            && self.lease_id == other.lease_id
    }
}

impl Eq for RendererBinding {}

impl RendererBinding {
    pub(super) fn new(
        route_incarnation_id: uuid::Uuid,
        player_scope: PlayerScope,
        identity: CanonicalOutputIdentity,
        generation: RouteGeneration,
        lease_id: OutputLeaseId,
        callback_gate: OutputCallbackGate,
    ) -> Self {
        Self {
            route_incarnation_id,
            player_scope,
            output_scope: None,
            identity,
            generation,
            lease_id,
            callback_gate,
        }
    }

    pub(super) fn new_scoped(
        route_incarnation_id: uuid::Uuid,
        output_scope: RendererOutputScope,
        player_scope: PlayerScope,
        identity: CanonicalOutputIdentity,
        generation: RouteGeneration,
        lease_id: OutputLeaseId,
        callback_gate: OutputCallbackGate,
    ) -> Self {
        Self {
            route_incarnation_id,
            player_scope,
            output_scope: Some(output_scope),
            identity,
            generation,
            lease_id,
            callback_gate,
        }
    }

    pub(crate) fn scope(&self) -> PlayerScope {
        self.player_scope
    }

    pub(crate) fn route_incarnation_id(&self) -> uuid::Uuid {
        self.route_incarnation_id
    }

    pub(crate) fn output_scope(&self) -> Option<&RendererOutputScope> {
        self.output_scope.as_ref()
    }

    pub(crate) fn identity(&self) -> &CanonicalOutputIdentity {
        &self.identity
    }

    pub(crate) fn generation(&self) -> RouteGeneration {
        self.generation
    }

    pub(crate) fn lease_id(&self) -> OutputLeaseId {
        self.lease_id
    }

    #[cfg(test)]
    pub(crate) fn callback_gate(&self) -> OutputCallbackGate {
        self.callback_gate.clone()
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    pub(super) fn callback_is_current(&self) -> bool {
        self.callback_gate.is_current()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_gate_starts_closed_and_opens_once() {
        let (owner, gate) = OutputCallbackGate::new_preparing();
        assert!(!gate.is_current());
        assert_eq!(owner.publish_current(), Ok(()));
        assert!(gate.is_current());
        assert_eq!(owner.publish_current(), Err(OutputCallbackGateError::Stale));
    }

    #[test]
    fn callback_gate_terminal_close_cannot_reopen() {
        let (owner, gate) = OutputCallbackGate::new_preparing();
        owner.close_terminal();
        assert!(!gate.is_current());
        assert_eq!(owner.publish_current(), Err(OutputCallbackGateError::Stale));
        assert!(!gate.is_current());
    }
}
