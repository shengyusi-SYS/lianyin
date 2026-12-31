//! Host-relative views used by the local and connected players.
use super::*;
use lianyin_share::structs::{invoke::*, zone_control::*};

pub(super) fn zone_output_id(provider: &EndpointId, host: &EndpointId, device_id: &str) -> String {
    if provider == host {
        device_id.to_owned()
    } else {
        crate::music_player::make_remote_device_id(provider, device_id)
    }
}

impl Handler {
    #[cfg(feature = "local-preview")]
    pub async fn add_device_to_zone(&self, params: AddDeviceToZoneInvoke) -> Result<ZoneOutputJoinOutcome> {
        anyhow::ensure!(
            crate::music_player::parse_remote_device_id(&params.device_id).is_none(),
            ZoneAccessError::Unsupported
        );
        self.attach_device_to_zone(params, None).await?;
        Ok(ZoneOutputJoinOutcome::Attached)
    }

    pub(crate) fn ensure_zone_peer(&self, endpoint: EndpointId) -> Result<()> {
        self.db.zone_peer_relationship_epoch(endpoint)?;
        Ok(())
    }

    pub(super) fn zone_local_endpoint(&self) -> Result<EndpointId> {
        Ok(self.local_endpoint_id().parse()?)
    }

    pub async fn get_zone_directory(&self, params: GetZoneDirectoryInvoke) -> Result<ZoneDirectory> {
        let host = self.zone_local_endpoint()?;
        #[cfg(feature = "local-preview")]
        anyhow::ensure!(
            params.endpoint_id.is_none_or(|endpoint| endpoint == host),
            ZoneAccessError::Unsupported
        );
        #[cfg(not(feature = "local-preview"))]
        if let Some(endpoint) = params.endpoint_id.filter(|endpoint| *endpoint != host) {
            self.ensure_zone_peer(endpoint)?;
            return self.endpoint_or_err()?.request_api().zone_directory(endpoint).await;
        }
        Ok(ZoneDirectory {
            schema_version: ZONE_SHARING_SCHEMA_VERSION,
            zones: self
                .db
                .get_all_zone_configs()?
                .into_iter()
                .map(|zone| ZoneSummary {
                    target: ZoneTarget {
                        zone_id: zone.id,
                        host_endpoint_id: host,
                    },
                    name: zone.name,
                })
                .collect(),
        })
    }

    pub(crate) async fn local_zone_member_details(
        &self,
        zone_id: ZoneId,
        viewer: EndpointId,
    ) -> Result<ZoneMemberDetails> {
        let host = self.zone_local_endpoint()?;
        let info = self
            .music_player_controller
            .get_all_zones()
            .await?
            .into_iter()
            .find(|zone| zone.id == zone_id);
        let config = self
            .db
            .get_zone_config(zone_id.clone())?
            .ok_or(ZoneAccessError::ZoneGone)?;
        let info = info.ok_or(ZoneAccessError::HostUnavailable)?;
        if viewer != host {
            self.ensure_zone_peer(viewer)?;
        }
        anyhow::ensure!(
            viewer == host
                || config
                    .collaboration
                    .members
                    .iter()
                    .any(|member| member.endpoint_id == viewer
                        && self
                            .db
                            .zone_peer_relationship_epoch(viewer)
                            .is_ok_and(|epoch| epoch == member.relationship_epoch)),
            ZoneAccessError::NotMember
        );
        Ok(ZoneMemberDetails {
            target: ZoneTarget {
                zone_id,
                host_endpoint_id: host,
            },
            revision: config.collaboration.revision,
            info,
            output_levels: config.output_levels,
            output_channels: if viewer == host {
                config.output_channels
            } else {
                Default::default()
            },
            output_device_names: config.output_device_names,
            members: config.collaboration.members,
            joins: config
                .collaboration
                .joins
                .into_iter()
                .map(|join| join.request)
                .filter(|join| viewer == host || join.client_endpoint_id == viewer)
                .collect(),
        })
    }

    pub async fn get_zone_member_details(&self, params: GetZoneMemberDetailsInvoke) -> Result<ZoneMemberDetails> {
        let local = self.zone_local_endpoint()?;
        if params.target.host_endpoint_id == local {
            return self.local_zone_member_details(params.target.zone_id, local).await;
        }
        #[cfg(feature = "local-preview")]
        anyhow::bail!(ZoneAccessError::Unsupported);
        #[cfg(not(feature = "local-preview"))]
        {
            self.joined_zone_member_details(params, local).await
        }
    }

    pub async fn get_device_zone_usage(&self, params: GetDeviceZoneUsageInvoke) -> Result<DeviceZoneUsage> {
        let local = self.zone_local_endpoint()?;
        let (provider, device_id) = crate::music_player::parse_remote_device_id(&params.device_id)
            .and_then(|(provider, device)| provider.parse::<EndpointId>().ok().map(|provider| (provider, device)))
            .unwrap_or((local, params.device_id.as_str()));
        // The output ID in a Zone is relative to its host, not to this viewer.
        let local_id = zone_output_id(&provider, &local, device_id);
        let local_default = zone_output_id(&provider, &local, DEFAULT_DEVICE_ID);
        let mut candidates = Vec::new();
        let mut usage = DeviceZoneUsage {
            pending: Vec::new(),
            zones: Vec::new(),
            unavailable: false,
        };
        if !matches!(params.scope, DeviceZoneUsageScope::Joined(_)) {
            for config in self.db.get_all_zone_configs()? {
                let devices = config.member_device_ids();
                let implicit_default = config.id == DEFAULT_ZONE_ID && provider == local;
                let exact = devices.contains(&local_id) || (implicit_default && device_id == DEFAULT_DEVICE_ID);
                let default_alias = devices.contains(&local_default) || implicit_default;
                if exact || default_alias {
                    candidates.push((
                        ZoneSummary {
                            target: ZoneTarget {
                                zone_id: config.id,
                                host_endpoint_id: local,
                            },
                            name: config.name,
                        },
                        exact,
                    ));
                }
            }
        }
        #[cfg(not(feature = "local-preview"))]
        self.append_joined_zone_usage(params.scope, &provider, device_id, &mut usage, &mut candidates)
            .await?;
        // A virtual default output identifies the current physical device only
        // when the existing device projection confirms it is the default.
        let default_matches = if candidates.iter().any(|(_, exact)| !exact) {
            let devices = if provider == local {
                self.get_local_output_devices(None).await
            } else {
                self.get_output_devices().await
            };
            match devices {
                Ok(devices) => match devices.iter().find(|device| device.id == params.device_id) {
                    Some(device) if device.endpoint_id.is_some() && device.candidate_online != Some(true) => {
                        usage.unavailable = true;
                        false
                    }
                    Some(device) => device.is_default,
                    None => {
                        usage.unavailable = true;
                        false
                    }
                },
                Err(_) => {
                    usage.unavailable = true;
                    false
                }
            }
        } else {
            false
        };
        usage.zones = candidates
            .into_iter()
            .filter_map(|(zone, exact)| (exact || default_matches).then_some(zone))
            .collect();
        Ok(usage)
    }
}

#[cfg(test)]
mod output_id_tests {
    use super::*;

    #[test]
    fn output_ids_are_relative_to_each_zone_host() {
        let local = iroh::SecretKey::from([81; 32]).public();
        let provider = iroh::SecretKey::from([82; 32]).public();
        let third = iroh::SecretKey::from([83; 32]).public();
        assert_eq!(zone_output_id(&local, &local, "speaker"), "speaker");
        assert_eq!(zone_output_id(&provider, &provider, "speaker"), "speaker");
        assert_eq!(
            zone_output_id(&provider, &third, "speaker"),
            crate::music_player::make_remote_device_id(&provider, "speaker")
        );
    }
}
