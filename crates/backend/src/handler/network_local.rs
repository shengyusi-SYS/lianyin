//! Keep the existing Invoke responses without constructing a peer or probing an address.
use anyhow::{Result, bail};
use lianyin_share::structs::invoke::{
    CancelFindDeviceInvoke, ConnectDirectInvoke, ConnectDirectReturn, FindDeviceFailure, FindDeviceInvoke,
    FindDeviceReturn, FixFirewallReturn, GetLocalPairingAddressesReturn, IrohRelayStatus, RemoveDirectAddressInvoke,
    RetryOfflineClientProbeInvoke, RetryOfflineClientProbeReturn, RetryOfflineClientProbeStatus,
};

use super::Handler;

impl Handler {
    pub async fn get_iroh_relay_status(&self) -> Result<IrohRelayStatus> {
        Ok(IrohRelayStatus::Disabled)
    }

    pub async fn find_device(&self, _: FindDeviceInvoke) -> Result<FindDeviceReturn> {
        Ok(Err(FindDeviceFailure::NetworkUnavailable))
    }

    pub async fn cancel_find_device(&self, _: CancelFindDeviceInvoke) -> Result<()> {
        Ok(())
    }

    pub async fn get_local_pairing_addresses(&self) -> Result<GetLocalPairingAddressesReturn> {
        Ok(Vec::new())
    }

    pub async fn connect_direct(&self, _: ConnectDirectInvoke) -> Result<ConnectDirectReturn> {
        bail!("Peer sharing is unavailable in the local preview")
    }

    pub async fn retry_offline_client_probe(
        &self,
        _: RetryOfflineClientProbeInvoke,
    ) -> Result<RetryOfflineClientProbeReturn> {
        Ok(RetryOfflineClientProbeReturn {
            status: RetryOfflineClientProbeStatus::NetworkUnavailable,
        })
    }

    pub async fn remove_direct_address(&self, _: RemoveDirectAddressInvoke) -> Result<()> {
        bail!("Peer sharing is unavailable in the local preview")
    }

    pub async fn fix_firewall(&self) -> Result<FixFirewallReturn> {
        bail!("Peer sharing is unavailable in the local preview")
    }
}
