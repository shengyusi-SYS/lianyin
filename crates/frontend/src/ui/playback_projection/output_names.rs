//! Display names are indexed by a full Zone target and a host-relative device ID.
//! A live directory uses the viewer's device IDs. Saved names use the host's.
use crate::i18n::I18n;
use bevy::prelude::Component;
use lianyin_share::{EndpointId, structs::zone_control::ZoneTarget};
use std::collections::HashMap;

#[derive(Component)]
pub(crate) struct ZoneOutputNames {
    pub viewer: EndpointId,
    pub names: HashMap<String, String>,
}

pub(crate) fn output_provider<'a>(target: &ZoneTarget, device_id: &'a str) -> (EndpointId, &'a str) {
    device_id
        .strip_prefix("remote:")
        .and_then(|remote| remote.split_once(':'))
        .and_then(|(provider, device)| Some((provider.parse::<EndpointId>().ok()?, device)))
        .unwrap_or((target.host_endpoint_id, device_id))
}

/// Resolve known output names by the full provider and device identity.
pub(crate) fn output_display_name<'a>(
    target: &ZoneTarget,
    device_id: &str,
    directories: impl Iterator<Item = &'a ZoneOutputNames>,
    cached: Option<&String>,
    i18n: &I18n,
) -> Option<String> {
    let (provider, device) = output_provider(target, device_id);
    let usable = |name: &&String| !name.trim().is_empty() && name.as_str() != device_id && name.as_str() != device;
    directories
        .filter_map(|directory| {
            let remote;
            let key = if provider == directory.viewer {
                device
            } else {
                remote = format!("remote:{provider}:{device}");
                &remote
            };
            directory.names.get(key)
        })
        .find(usable)
        .or_else(|| cached.filter(usable))
        .cloned()
        .or_else(|| default_output_name(target, device_id, i18n))
}

pub(crate) fn default_output_name(target: &ZoneTarget, device_id: &str, i18n: &I18n) -> Option<String> {
    (output_provider(target, device_id).1 == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID)
        .then(|| i18n.t("connection-system-output"))
}
