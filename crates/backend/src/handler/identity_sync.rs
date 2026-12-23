use anyhow::Result;
use lianyin_share::structs::{
    emit::{EmitSenderTrait, LocalIdentityChangedMsg},
    identity::{LocalIdentity, LocalIdentityInfo, OutboundTrust},
    request::IdentityChangedNotification,
};
use tracing::{debug, warn};

use super::Handler;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalIdentityUpdateSource {
    UserRename,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LocalIdentityUpdateEffect {
    changed: bool,
}

fn apply_display_name_update(
    identity: &mut LocalIdentity,
    source: LocalIdentityUpdateSource,
    candidate_name: &str,
) -> LocalIdentityUpdateEffect {
    if identity.display_name == candidate_name {
        return LocalIdentityUpdateEffect { changed: false };
    }

    match source {
        LocalIdentityUpdateSource::UserRename => {
            identity.set_display_name(candidate_name.to_string());
        }
    }

    LocalIdentityUpdateEffect { changed: true }
}

impl Handler {
    pub(crate) async fn replay_local_identity_to_peer(&self, endpoint_id: &str) -> Result<()> {
        let info = self.db.get_auth_identity()?.to_public_info();
        self.endpoint_or_err()?
            .request_api()
            .notify_identity_changed(
                endpoint_id,
                IdentityChangedNotification {
                    display_name: info.display_name.clone(),
                    device_type: info.device_type.clone(),
                },
            )
            .await?;

        debug!(endpoint_redacted = true, "Replayed local identity to trusted peer");
        Ok(())
    }

    pub(crate) async fn apply_local_identity_display_name(
        &self,
        source: LocalIdentityUpdateSource,
        candidate_name: String,
    ) -> Result<LocalIdentityInfo> {
        let (update, info) = self.db.update_auth_identity_with(|identity| {
            let update = apply_display_name_update(identity, source, &candidate_name);
            let info = identity.to_public_info();
            Ok((update.changed, (update, info)))
        })?;

        if !update.changed {
            debug!(?source, "Local identity display name unchanged");
            return Ok(info);
        }

        if let Some(endpoint_server) = self.endpoint() {
            endpoint_server.publish_discovery_identity(&info)?;
        }

        self.emit_sender
            .local_identity_changed(LocalIdentityChangedMsg::from(info.clone()))
            .await;

        let notification = IdentityChangedNotification {
            display_name: info.display_name.clone(),
            device_type: info.device_type.clone(),
        };

        let trusted_ids: Vec<String> = match self.db.get_peers() {
            Ok(peers) => peers
                .into_iter()
                .filter(|peer| matches!(peer.outbound_trust, OutboundTrust::Bound | OutboundTrust::Authorized))
                .map(|peer| peer.public_key.to_string())
                .collect(),
            Err(error) => {
                warn!(
                    error = %error,
                    "Local identity was published, but trusted Peer notifications were skipped because Peer state is unreadable"
                );
                Vec::new()
            }
        };

        if let Some(endpoint_server) = self.endpoint() {
            tokio::spawn(async move {
                for endpoint_id in &trusted_ids {
                    if let Err(error) = endpoint_server
                        .request_api()
                        .notify_identity_changed(endpoint_id, notification.clone())
                        .await
                    {
                        warn!(endpoint_id = %endpoint_id, error = %error, "Failed to notify identity change");
                    }
                }
            });
        }

        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalIdentityUpdateSource, apply_display_name_update};
    use iroh::SecretKey;
    use lianyin_share::structs::identity::{DeviceType, LocalIdentity};

    fn bootstrap_identity(name: &str) -> LocalIdentity {
        let secret = SecretKey::generate();
        LocalIdentity::build(
            secret.public(),
            secret.to_bytes().to_vec(),
            name.to_string(),
            String::new(),
            DeviceType::Desktop,
        )
    }

    #[tokio::test]
    async fn identical_name_is_noop_without_remote_notify() {
        let mut identity = bootstrap_identity("same");

        let effect = apply_display_name_update(&mut identity, LocalIdentityUpdateSource::UserRename, "same");

        assert!(!effect.changed);
    }
}
