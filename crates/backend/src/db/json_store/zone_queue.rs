//! Hosted Queue access shares the original membership/configuration lock.

use super::*;
use lianyin_share::{EndpointId, structs::zone_control::ZoneClientMembership};

impl JsonStore {
    /// The callback may enter SQLite, but must not re-enter JSON or await.
    /// This is the same lock used by membership, permission and workspace writes.
    pub(crate) fn with_hosted_zone<T>(
        &self,
        target: &ZoneTarget,
        caller: EndpointId,
        commit: impl FnOnce(Option<&ZoneClientMembership>) -> Result<T>,
    ) -> Result<T> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let identity: LocalIdentity = self.load("identity.json")?.ok_or(ZoneAccessError::HostUnavailable)?;
        anyhow::ensure!(
            identity.public_key == target.host_endpoint_id,
            ZoneAccessError::InvalidRequest
        );
        let zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let zone = zones
            .iter()
            .find(|zone| zone.id == target.zone_id)
            .ok_or(ZoneAccessError::ZoneGone)?;
        let member = if caller == identity.public_key {
            None
        } else {
            Some(self.zone_member_in_config(zone, caller)?)
        };
        commit(member.as_ref())
    }
}
