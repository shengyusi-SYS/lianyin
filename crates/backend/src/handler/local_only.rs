//! Shared GUI/CLI commands whose owners are absent in the local player.
use super::Handler;
use anyhow::{Result, bail};
use lianyin_share::structs::sharing::SharingNotification;
use lianyin_share::structs::{commercial_authorization::CommercialCurrentLoginState, invoke::*};

// The shared actor/fixture constructors accept a relay store. There are no
// grants or session tokens to manage without the serving and forwarding paths.
pub(crate) mod relay {
    #[derive(Clone, Default)]
    pub struct RemoteStreamRelayStore;

    impl RemoteStreamRelayStore {
        pub fn new() -> Self {
            Self
        }
    }
}

impl Handler {
    pub async fn get_pending_requests(&self) -> Result<GetPendingRequestsReturn> {
        Ok(GetPendingRequestsReturn { requests: Vec::new() })
    }

    pub(crate) fn check_permission(&self, _: &str, _: lianyin_share::structs::permission::Permissions) -> Result<()> {
        bail!("Peer sharing is unavailable in the local preview")
    }

    pub async fn get_joined_zones(&self) -> Result<GetJoinedZonesReturn> {
        Ok(Vec::new())
    }

    pub async fn get_pending_zone_joins(&self) -> Result<GetPendingZoneJoinsReturn> {
        Ok(Vec::new())
    }

    // Local edits still commit normally, without enumerating or notifying remote subscribers.
    pub(crate) async fn publish_library_member_changes(&self, _: std::collections::BTreeSet<String>) {}
    pub(crate) async fn broadcast_to_subscribers(&self, _: &str, _: &str, _: SharingNotification, _: Option<&str>) {}
    pub(crate) async fn notify_committed_subscribers(&self, _: Vec<String>, _: SharingNotification) {}

    pub async fn get_commercial_authorization(&self) -> Result<GetCommercialAuthorizationReturn> {
        Ok(self.commercial_authorization.display_projection())
    }
    pub async fn get_current_commercial_login(&self) -> Result<GetCurrentCommercialLoginReturn> {
        Ok(CommercialCurrentLoginState::Idle)
    }
    pub async fn get_assisted_activation(&self) -> Result<GetAssistedActivationReturn> {
        Ok(Default::default())
    }
    pub async fn get_discovered_clients(&self) -> Result<GetDiscoveredClientsReturn> {
        Ok(Vec::new())
    }
    pub async fn get_discovery_candidates(&self) -> Result<GetDiscoveryCandidatesReturn> {
        Ok(Vec::new())
    }
}

macro_rules! unavailable {
    ($($method:ident($($arg:ty)?) -> $reply:ty;)*) => {
        impl Handler {
            $(pub async fn $method(&self $(, _: $arg)?) -> Result<$reply> {
                bail!("This operation is unavailable in the local preview")
            })*
        }
    }
}

unavailable! {
    set_assisted_activation_receiving(SetAssistedActivationReceivingInvoke) -> SetAssistedActivationReceivingReturn;
    open_commercial_page(OpenCommercialPageInvoke) -> ();
    get_commercial_page_url(GetCommercialPageUrlInvoke) -> String;
    start_assisted_activation(StartAssistedActivationInvoke) -> StartAssistedActivationReturn;
    cancel_assisted_activation(CancelAssistedActivationInvoke) -> CancelAssistedActivationReturn;
    prepare_assisted_activation_account(PrepareAssistedActivationAccountInvoke) -> PrepareAssistedActivationAccountReturn;
    decide_assisted_activation(DecideAssistedActivationInvoke) -> DecideAssistedActivationReturn;
    start_commercial_login(StartCommercialLoginInvoke) -> StartCommercialLoginReturn;
    poll_commercial_device_login(PollCommercialDeviceLoginInvoke) -> PollCommercialDeviceLoginReturn;
    cancel_commercial_device_login(CancelCommercialDeviceLoginInvoke) -> CancelCommercialDeviceLoginReturn;
    refresh_commercial_authorization() -> RefreshCommercialAuthorizationReturn;
    refresh_current_commercial_login() -> RefreshCurrentCommercialLoginReturn;
    reopen_current_commercial_login() -> ReopenCurrentCommercialLoginReturn;
    start_commercial_device_login() -> StartCommercialDeviceLoginReturn;
    logout_commercial_platform_session() -> LogoutCommercialPlatformSessionReturn;
    start_commercial_trial() -> StartCommercialTrialReturn;
    enable_commercial_current_device() -> EnableCommercialCurrentDeviceReturn;
    initiate_pairing(InitiatePairingInvoke) -> InitiatePairingReturn;
    confirm_pairing(ConfirmPairingInvoke) -> ConfirmPairingReturn;
    continue_pairing(ContinuePairingInvoke) -> ContinuePairingReturn;
    get_pairing_status(GetPairingStatusInvoke) -> GetPairingStatusReturn;
    cancel_pairing(CancelPairingInvoke) -> ();
    get_remote_library(GetRemoteLibraryInvoke) -> GetRemoteLibraryReturn;
    get_remote_output_devices(GetRemoteOutputDevicesInvoke) -> GetRemoteOutputDevicesReturn;
    send_access_request(SendAccessRequestInvoke) -> SendAccessRequestReturn;
    cancel_access_request(CancelAccessRequestInvoke) -> CancelAccessRequestReturn;
    approve_access_request(ApproveAccessRequestInvoke) -> ();
    reject_access_request(RejectAccessRequestInvoke) -> ();
    revoke_access(RevokeAccessInvoke) -> ();
    relinquish_inbound_access(RelinquishInboundAccessInvoke) -> RelinquishInboundAccessReturn;
    block_peer(BlockPeerInvoke) -> ();
    update_permissions(UpdatePermissionsInvoke) -> ();
    update_network_policy(UpdateNetworkPolicyInvoke) -> ();
    get_network_policy() -> GetNetworkPolicyReturn;
    update_outbound_trust(UpdateOutboundTrustInvoke) -> ();
    unblock_peer(UnblockPeerInvoke) -> ();
    update_peer_nickname(UpdatePeerNicknameInvoke) -> ();
    ping(PingInvoke) -> PingReturn;
    ping_all() -> PingAllReturn;
    request_remote_claim(RequestRemoteClaimInvoke) -> RequestRemoteClaimReturn;
    release_remote_claim(ReleaseRemoteClaimInvoke) -> ReleaseRemoteClaimReturn;
    cancel_remote_claim_request(CancelRemoteClaimRequestInvoke) -> CancelRemoteClaimRequestReturn;
    update_library_shared(UpdateLibrarySharedInvoke) -> ();
    update_musiclist_shared(UpdateMusiclistSharedInvoke) -> ();
    get_remote_shared_musiclists(GetRemoteSharedMusiclistsInvoke) -> GetRemoteSharedMusiclistsReturn;
    get_remote_shared_libraries(GetRemoteSharedLibrariesInvoke) -> GetRemoteSharedLibrariesReturn;
    get_remote_musiclist_detail(GetRemoteMusiclistDetailInvoke) -> GetRemoteMusiclistDetailReturn;
    get_remote_library_musics(GetRemoteLibraryMusicsInvoke) -> GetRemoteLibraryMusicsReturn;
    invalidate_remote_library_read(InvalidateRemoteLibraryReadInvoke) -> InvalidateRemoteLibraryReadReturn;
    fetch_remote_covers(FetchRemoteCoversInvoke) -> FetchRemoteCoversReturn;
    get_sharing_settings() -> GetSharingSettingsReturn;
    update_sharing_settings(UpdateSharingSettingsInvoke) -> ();
    get_zone_peer_policy(GetZonePeerPolicyInvoke) -> GetZonePeerPolicyReturn;
    set_zone_peer_policy(SetZonePeerPolicyInvoke) -> SetZonePeerPolicyReturn;
    invite_zone_client(InviteZoneClientInvoke) -> InviteZoneClientReturn;
    request_zone_join(RequestZoneJoinInvoke) -> RequestZoneJoinReturn;
    get_zone_join_status(GetZoneJoinStatusInvoke) -> GetZoneJoinStatusReturn;
    respond_zone_join(RespondZoneJoinInvoke) -> RespondZoneJoinReturn;
    cancel_zone_join(CancelZoneJoinInvoke) -> CancelZoneJoinReturn;
    set_zone_client_capabilities(SetZoneClientCapabilitiesInvoke) -> SetZoneClientCapabilitiesReturn;
    remove_zone_client(RemoveZoneClientInvoke) -> RemoveZoneClientReturn;
    leave_shared_zone(LeaveSharedZoneInvoke) -> LeaveSharedZoneReturn;
    get_device_zone_join_policy(GetDeviceZoneJoinPolicyInvoke) -> GetDeviceZoneJoinPolicyReturn;
    set_device_zone_join_policy(SetDeviceZoneJoinPolicyInvoke) -> SetDeviceZoneJoinPolicyReturn;
}
