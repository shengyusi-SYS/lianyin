//! Explicit output-policy control follows the existing relation's session owner.
use super::*;
use helpers::{RemoteRelationWait, RemoteRelationWaiter};

impl DeviceManager {
    pub(super) async fn begin_remote_output_route_resume(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        zone_id: ZoneId,
        device_id: DeviceId,
        operation_id: uuid::Uuid,
        observed_version: u64,
        reply: ractor::RpcReplyPort<bool>,
    ) {
        let Some(entry) = state
            .remote_relation_convergence
            .get_mut(&device_id)
            .filter(|entry| entry.zone_id == zone_id && entry.phase() != RemoteRelationPhase::TerminalDeletePending)
        else {
            let _ = reply.send(false);
            return;
        };
        let endpoint = entry.relation.owner_endpoint_id;
        entry.readiness_waiters.retain(|waiter| !waiter.reply.is_closed());
        entry.readiness_waiters.push(RemoteRelationWaiter {
            kind: RemoteRelationWait::OutputRouteResume {
                operation_id,
                observed_version,
                in_flight: None,
            },
            reply,
        });
        Self::wake_remote_relations(state, myself, endpoint, Some(&device_id));
        Self::drive_remote_output_route_resume(state, myself, &device_id).await;
    }

    pub(super) async fn drive_remote_output_route_resume(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        device_id: &str,
    ) {
        let ready = state.remote_relation_convergence.get(device_id).is_some_and(|entry| {
            matches!(
                entry.phase(),
                RemoteRelationPhase::Active | RemoteRelationPhase::AwaitingAttach { .. }
            ) && entry.readiness_waiters.iter().any(|waiter| {
                !waiter.reply.is_closed()
                    && matches!(
                        waiter.kind,
                        RemoteRelationWait::OutputRouteResume { in_flight: None, .. }
                    )
            })
        });
        if !ready {
            return;
        }
        // This local actor creation consumes the established session under the
        // same mailbox owner. The remote control RPC itself runs outside it.
        let actor = Self::get_or_create_remote_proxy(state, myself, device_id).await;
        let proxy = actor.and_then(|actor| {
            state
                .remote_proxies
                .get(device_id)
                .filter(|proxy| proxy.actor.get_id() == actor.get_id())
                .cloned()
        });
        let Some(entry) = state.remote_relation_convergence.get_mut(device_id) else {
            return;
        };
        for mut waiter in std::mem::take(&mut entry.readiness_waiters) {
            if waiter.reply.is_closed() {
                continue;
            }
            if let RemoteRelationWait::OutputRouteResume {
                operation_id,
                observed_version,
                in_flight,
            } = &mut waiter.kind
                && in_flight.is_none()
            {
                let Some(proxy) = proxy.clone() else {
                    let _ = waiter.reply.send(false);
                    continue;
                };
                let actor_id = proxy.actor.get_id();
                let incarnation = proxy.incarnation;
                *in_flight = Some((actor_id, incarnation));
                let operation_id = *operation_id;
                let observed_version = *observed_version;
                let manager = myself.clone();
                let device_id = device_id.to_owned();
                tokio::spawn(async move {
                    let released = matches!(ractor::call!(proxy.actor, |reply| LocalDeviceMessage::ResumeOutputRoute {
                        observed_version, reply,
                    }), Ok(Ok(response)) if response.released);
                    let _ = manager.cast(DeviceManagerMessage::RemoteRelationOutputRouteResumed {
                        device_id,
                        operation_id,
                        actor_id,
                        incarnation,
                        released,
                    });
                });
            }
            entry.readiness_waiters.push(waiter);
        }
    }

    pub(super) async fn complete_remote_output_route_resume(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        device_id: DeviceId,
        operation_id: uuid::Uuid,
        actor_id: ractor::ActorId,
        incarnation: ProxyIncarnation,
        released: bool,
    ) {
        let current = state
            .remote_proxies
            .get(&device_id)
            .is_some_and(|proxy| proxy.actor.get_id() == actor_id && proxy.incarnation == incarnation);
        let Some(entry) = state.remote_relation_convergence.get_mut(&device_id) else {
            return;
        };
        for mut waiter in std::mem::take(&mut entry.readiness_waiters) {
            if waiter.reply.is_closed() {
                continue;
            }
            if let RemoteRelationWait::OutputRouteResume {
                operation_id: expected,
                in_flight,
                ..
            } = &mut waiter.kind
                && *expected == operation_id
                && *in_flight == Some((actor_id, incarnation))
            {
                if current {
                    // A current-session rejection is final, including a newer
                    // output-policy version. It is not a reason to retry.
                    let _ = waiter.reply.send(released);
                    continue;
                }
                // Only necessary session handoff retains this waiter. Generic
                // invalidation/removal/authority changes drop it at their owner.
                *in_flight = None;
            }
            entry.readiness_waiters.push(waiter);
        }
        Self::drive_remote_output_route_resume(state, myself, &device_id).await;
    }
}
