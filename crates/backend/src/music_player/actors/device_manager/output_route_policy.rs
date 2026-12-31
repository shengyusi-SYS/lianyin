//! DeviceManager-retained output policy; route owners submit actual-stream evidence.
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use lianyin_share::structs::player_state::OutputRoutePolicySnapshot;

pub(crate) type SharedOutputRoutePolicy = Arc<Mutex<OutputRoutePolicy>>;

#[derive(Default)]
pub(crate) struct OutputRoutePolicy {
    snapshot: OutputRoutePolicySnapshot,
    recovery_device_ids: HashSet<String>,
    disconnected_device_ids: HashSet<String>,
}

impl OutputRoutePolicy {
    pub(crate) fn snapshot(&self) -> OutputRoutePolicySnapshot {
        self.snapshot
    }

    pub(crate) fn update_output_devices<'a>(
        &mut self,
        devices: impl IntoIterator<Item = (&'a str, &'a cpal::DeviceDescription)>,
    ) {
        self.recovery_device_ids = devices
            .into_iter()
            .filter(|(_, description)| {
                matches!(
                    description.device_type(),
                    cpal::DeviceType::Headphones | cpal::DeviceType::Headset
                ) || description.interface_type() == cpal::InterfaceType::Bluetooth
            })
            .map(|(id, _)| id.to_owned())
            .collect();
        self.disconnected_device_ids
            .retain(|id| self.recovery_device_ids.contains(id));
    }

    pub(crate) fn retain_restriction(&mut self, previous: OutputRoutePolicySnapshot) {
        if previous.headphones_disconnected {
            self.snapshot.version = self.snapshot.version.max(previous.version).saturating_add(1);
            self.snapshot.headphones_disconnected = true;
        }
    }

    pub(crate) fn headphones_disconnected(&mut self) {
        // Enumeration and NOISY arrive independently. An old route still
        // present at this boundary cannot prove a subsequent reconnection.
        self.disconnected_device_ids
            .extend(self.recovery_device_ids.iter().cloned());
        self.snapshot.version = self.snapshot.version.checked_add(1).unwrap_or(u64::MAX);
        self.snapshot.headphones_disconnected = true;
    }

    pub(crate) fn resume(&mut self, observed_version: u64) -> bool {
        if !self.snapshot.headphones_disconnected {
            return true;
        }
        if self.snapshot.version != observed_version || observed_version == u64::MAX {
            return false;
        }
        self.snapshot.version += 1;
        self.snapshot.headphones_disconnected = false;
        self.disconnected_device_ids.clear();
        true
    }

    pub(crate) fn observe_actual_device(&mut self, observed_version: u64, device_id: &str) -> bool {
        if !self.recovery_device_ids.contains(device_id) || self.disconnected_device_ids.contains(device_id) {
            return false;
        }
        self.resume(observed_version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::types::DeviceManagerMessage;
    use ractor::{Actor, ActorProcessingErr, ActorRef};

    struct PolicyProjection;
    #[ractor::async_trait]
    impl Actor for PolicyProjection {
        type Msg = DeviceManagerMessage;
        type State = tokio::sync::mpsc::UnboundedSender<OutputRoutePolicySnapshot>;
        type Arguments = Self::State;
        async fn pre_start(
            &self,
            _: ActorRef<Self::Msg>,
            state: Self::Arguments,
        ) -> Result<Self::State, ActorProcessingErr> {
            Ok(state)
        }
        async fn handle(
            &self,
            _: ActorRef<Self::Msg>,
            message: Self::Msg,
            state: &mut Self::State,
        ) -> Result<(), ActorProcessingErr> {
            if let DeviceManagerMessage::OutputRoutePolicyChanged { snapshot, .. } = message {
                let _ = state.send(snapshot);
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn output_route_ux_actual_headphone_observation_releases_only_current_binding() {
        use crate::music_player::actors::local_device::{
            output_slot::OutputRouteOwner, renderer_binding::CanonicalOutputIdentity,
        };
        use sendspin::audio::{OutputRouteObservation, RendererOwner, RendererQueueLimits};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (manager, join) = Actor::spawn(None, PolicyProjection, tx).await.unwrap();
        let device = cpal::DeviceId::new(cpal::default_host().id(), "synthetic-headphones");
        let policy = Arc::new(Mutex::new(OutputRoutePolicy::default()));
        let description = cpal::DeviceDescriptionBuilder::new("test output")
            .device_type(cpal::DeviceType::Headphones)
            .direction(cpal::DeviceDirection::Output)
            .build();
        policy
            .lock()
            .unwrap()
            .update_output_devices([(device.to_string().as_str(), &description)]);
        policy.lock().unwrap().headphones_disconnected();
        let mut route = OutputRouteOwner::new(CanonicalOutputIdentity::from_authoritative_ids("test", "default"));
        route.configure_policy(policy.clone(), "default".into(), manager.clone());
        let renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let binding = route.try_acquire(renderer.mint_scope().unwrap()).unwrap();
        let observed = route.policy_snapshot().version;
        assert!(
            !route
                .observe_actual_output(&binding, observed, OutputRouteObservation::Unknown)
                .unwrap()
        );
        policy.lock().unwrap().headphones_disconnected();
        assert!(
            !route
                .observe_actual_output(&binding, observed, OutputRouteObservation::Device(device.clone()))
                .unwrap()
        );
        let current = route.policy_snapshot().version;
        policy.lock().unwrap().update_output_devices([]);
        policy
            .lock()
            .unwrap()
            .update_output_devices([(device.to_string().as_str(), &description)]);
        assert!(
            route
                .observe_actual_output(&binding, current, OutputRouteObservation::Device(device.clone()))
                .unwrap()
        );
        let published = rx.recv().await.unwrap();
        assert!(!published.headphones_disconnected);
        route.invalidate(&binding).unwrap();
        policy.lock().unwrap().headphones_disconnected();
        assert!(
            route
                .observe_actual_output(&binding, current, OutputRouteObservation::Device(device))
                .is_err()
        );
        assert!(route.policy_snapshot().headphones_disconnected);
        manager.stop(None);
        join.await.unwrap();
    }

    #[test]
    fn output_route_bluetooth_residual_device_is_not_a_reconnection() {
        let description = cpal::DeviceDescriptionBuilder::new("Bluetooth output")
            .interface_type(cpal::InterfaceType::Bluetooth)
            .direction(cpal::DeviceDirection::Output)
            .build();
        let mut policy = OutputRoutePolicy::default();
        policy.update_output_devices([("aaudio:8", &description)]);
        policy.headphones_disconnected();
        let version = policy.snapshot().version;
        policy.update_output_devices([("aaudio:8", &description)]);
        assert!(
            !policy.observe_actual_device(version, "aaudio:8"),
            "the old Bluetooth route can linger after NOISY"
        );
        policy.update_output_devices([]);
        policy.update_output_devices([("aaudio:8", &description)]);
        assert!(policy.observe_actual_device(version, "aaudio:8"));
        policy.headphones_disconnected();
        let version = policy.snapshot().version;
        assert!(
            policy.resume(version),
            "explicit use of the current output remains available"
        );
    }

    #[test]
    fn output_route_bluetooth_actual_a2dp_output_releases_restriction() {
        use cpal::{DeviceDescriptionBuilder, DeviceDirection, DeviceType, InterfaceType};
        // CPAL's Android A2DP mapping preserves Bluetooth without claiming headphones.
        let a2dp = DeviceDescriptionBuilder::new("test Bluetooth output")
            .device_type(DeviceType::Unknown)
            .interface_type(InterfaceType::Bluetooth)
            .direction(DeviceDirection::Output)
            .build();
        let speaker = DeviceDescriptionBuilder::new("test built-in output")
            .device_type(DeviceType::Speaker)
            .interface_type(InterfaceType::BuiltIn)
            .direction(DeviceDirection::Output)
            .build();
        let mut policy = OutputRoutePolicy::default();
        policy.headphones_disconnected();
        let version = policy.snapshot().version;
        policy.update_output_devices([("aaudio:2335", &a2dp), ("aaudio:2", &speaker)]);
        assert!(
            policy.snapshot().headphones_disconnected,
            "enumeration alone is not a routed output"
        );
        assert!(!policy.observe_actual_device(version, "aaudio:2"));
        assert!(policy.observe_actual_device(version, "aaudio:2335"));
        assert!(!policy.snapshot().headphones_disconnected);
    }

    #[test]
    fn output_route_ux_new_noisy_fact_rejects_old_resume_and_unknown_route() {
        let mut policy = OutputRoutePolicy::default();
        let description = cpal::DeviceDescriptionBuilder::new("test output")
            .device_type(cpal::DeviceType::Headphones)
            .direction(cpal::DeviceDirection::Output)
            .build();
        policy.update_output_devices([("aaudio:8", &description)]);
        policy.headphones_disconnected();
        let first = policy.snapshot();
        policy.headphones_disconnected();
        assert!(!policy.resume(first.version));
        let current = policy.snapshot();
        assert!(current.headphones_disconnected);
        assert!(!policy.observe_actual_device(current.version, "aaudio:2"));
        assert!(policy.snapshot().headphones_disconnected);
        policy.update_output_devices([]);
        policy.update_output_devices([("aaudio:8", &description)]);
        assert!(policy.observe_actual_device(current.version, "aaudio:8"));
        assert!(!policy.snapshot().headphones_disconnected);
        policy.headphones_disconnected();
        assert!(policy.resume(policy.snapshot().version));
        assert!(!policy.snapshot().headphones_disconnected);
    }
}

impl super::DeviceManager {
    /// Re-enumerating an output cannot clear the route owner's protection.
    pub(super) fn output_route_policy(
        state: &super::DeviceManagerState,
        device_id: &str,
    ) -> Option<OutputRoutePolicySnapshot> {
        if device_id.starts_with(super::helpers::REMOTE_DEVICE_PREFIX) {
            state.remote_devices.get(device_id)?.info.output_route_policy
        } else {
            Some(
                state
                    .output_route_policies
                    .get(device_id)?
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .snapshot(),
            )
        }
    }

    #[cfg(feature = "sync-kernel")]
    pub(super) fn attach_output_route_policy(
        state: &mut super::DeviceManagerState,
        myself: &ractor::ActorRef<crate::music_player::types::DeviceManagerMessage>,
        device_id: &str,
    ) {
        let route = if device_id == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID {
            state.default_output_route.clone()
        } else {
            state.devices.get(device_id).map(|runtime| runtime.output_route.clone())
        };
        let Some(route) = route else { return };
        let candidate = state
            .output_route_policies
            .entry(device_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(OutputRoutePolicy::default())))
            .clone();
        let policy = route
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .configure_policy(candidate, device_id.to_owned(), myself.clone());
        policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update_output_devices(
                state
                    .devices
                    .values()
                    .map(|runtime| (runtime.info.id.as_str(), &runtime.info.description)),
            );
        state.output_route_policies.insert(device_id.to_owned(), policy);
    }

    pub(super) async fn handle_audio_output_became_noisy(
        state: &mut super::DeviceManagerState,
        myself: &ractor::ActorRef<crate::music_player::types::DeviceManagerMessage>,
    ) {
        #[cfg(feature = "sync-kernel")]
        {
            let mut affected = Vec::new();
            if !state.default_replacement_replies.is_empty()
                || state
                    .device_users
                    .get(lianyin_share::structs::player_state::DEFAULT_DEVICE_ID)
                    .is_some_and(|users| {
                        users
                            .iter()
                            .any(|user| matches!(user, crate::music_player::types::DeviceUser::Zone(_)))
                    })
                || state.default_output_route.as_ref().is_some_and(|route| {
                    route
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .has_output_bindings()
                })
            {
                affected.push(lianyin_share::structs::player_state::DEFAULT_DEVICE_ID.to_string());
            }
            affected.extend(
                state
                    .devices
                    .iter()
                    .filter(|(_, runtime)| {
                        matches!(
                            runtime.info.description.device_type(),
                            cpal::DeviceType::Headphones | cpal::DeviceType::Headset
                        ) && runtime
                            .output_route
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .has_output_bindings()
                    })
                    .map(|(id, _)| id.clone()),
            );
            // Close every affected callback before awaiting any original owner exit.
            let mut removed = Vec::with_capacity(affected.len());
            for id in &affected {
                Self::publish_precise_route_invalidation(id);
                Self::attach_output_route_policy(state, myself, id);
                let version = state.output_route_policies.get(id).map(|policy| {
                    let mut policy = policy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    policy.headphones_disconnected();
                    policy.snapshot().version
                });
                removed.push((
                    id.clone(),
                    crate::music_player::types::DeviceLostReason::HeadphonesDisconnected { version },
                ));
                let route = if id == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID {
                    state.default_output_route.clone()
                } else {
                    state.devices.get(id).map(|runtime| runtime.output_route.clone())
                };
                if let Some(route) = route {
                    route
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .fence_output_bindings();
                }
            }
            Self::commit_local_snapshot_if_ready(state, !affected.is_empty());
            if !affected.is_empty()
                && let Some(zone_manager) = &state.zone_manager
            {
                let _ = zone_manager.cast(crate::music_player::types::ZoneManagerMessage::DevicesUpdated {
                    removed,
                    added: Vec::new(),
                    fenced_zone_lifetimes: Default::default(),
                });
            }
            for id in affected {
                // NOISY retires audio, not the authorized device session. Keep
                // the original Actor available for the controller's exact
                // Evict/Teardown ACK. A real runtime failure still uses the
                // ordinary Actor/session exit path.
                let actor = if id == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID {
                    state.default_local_device.as_ref()
                } else {
                    state.devices.get(&id).and_then(|runtime| runtime.local_device.as_ref())
                };
                if let Some(actor) = actor {
                    for user in state.device_users.get(&id).into_iter().flatten() {
                        if let crate::music_player::types::DeviceUser::RemoteSession { session_id, .. } = user {
                            let _ = actor.cast(crate::music_player::types::LocalDeviceMessage::EvictPipeline {
                                session_id: session_id.clone().into(),
                                reason: crate::music_player::types::SessionLifecycleReason::DeviceRemoved,

                                reply: None,
                            });
                        }
                    }
                }
            }
        }
        #[cfg(not(feature = "sync-kernel"))]
        let _ = (state, myself);
    }
}
