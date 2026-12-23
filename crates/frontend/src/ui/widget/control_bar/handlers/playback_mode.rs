use super::*;

pub(super) fn playback_mode_button_availability(
    zone_id: &str,
    state: Option<&lianyin_share::structs::player_state::PlayerState>,
    cache: &PlayerStateCache,
    gate: &PlaybackModeInvokeGate,
) -> (bool, bool) {
    let has_queue = state.and_then(|state| state.music_list_id.as_ref()).is_some();
    let shuffle_pending = state
        .and_then(|state| state.active_working_order.as_ref())
        .is_some_and(|working_order| working_order.state == WorkingOrderAuthorityState::ShufflePending);
    let enabled = has_queue
        && super::zone_binding::control_bar_capabilities(cache, zone_id)
            .is_ok_and(|caps| caps.allows(lianyin_share::structs::permission::Permissions::ZONE_TRANSPORT));
    let loop_enabled = enabled && !gate.loop_in_flight;
    let order_enabled = enabled && !shuffle_pending && !gate.order_in_flight;
    (loop_enabled, order_enabled)
}

#[derive(Clone, Copy)]
pub(super) enum PlaybackModeGateField {
    Loop,
    Order,
}

pub(super) fn finish_playback_mode_invoke(
    gate_field: PlaybackModeGateField,
    zone_id: &str,
    invoke_result: anyhow::Result<()>,
) -> CommandQueue {
    let warning_key = match gate_field {
        PlaybackModeGateField::Loop => "playback-loop-mode-change-failed",
        PlaybackModeGateField::Order => "playback-order-mode-change-failed",
    };
    let zone_id = zone_id.to_string();
    let mut cq = CommandQueue::default();
    cq.push(move |world: &mut World| {
        match gate_field {
            PlaybackModeGateField::Loop => {
                world.resource_mut::<PlaybackModeInvokeGate>().loop_in_flight = false;
            }
            PlaybackModeGateField::Order => {
                world.resource_mut::<PlaybackModeInvokeGate>().order_in_flight = false;
            }
        }

        if let Err(err) = invoke_result {
            tracing::error!(%zone_id, error = %err, "Control bar: playback mode invoke failed");
            world.commands().trigger(WarningEvent {
                i18n_key: warning_key.to_string(),
                args: std::collections::HashMap::new(),
            });
        }
    });
    cq
}
