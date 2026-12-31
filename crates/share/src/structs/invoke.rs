//! # Invoke 定义模块
//!
//! 定义前端→后端的所有调用（Invoke）消息类型。
//!
//! ## 架构说明
//!
//! 通过 `with_invoke_table!` 宏在一处定义所有 Invoke 变体，
//! 自动生成 `Ivk` 枚举和 `InvokeSenderTrait` trait，
//! 并导出宏供 `invoke_sender.rs` 和 `invoke_handler.rs` 自动生成实现代码。
//!
//! ## 模块结构
//!
//! - `playback` — 播放控制、设备/区域管理、音乐查询
//! - `management` — 数据管理、文件系统、身份、设置、网络诊断
//! - `sharing_types` — 共享、克隆、收藏
//! - `access_types` — 访问控制、PIN 配对
//!
//! ## 添加新 Invoke
//!
//! 1. 在对应子模块中定义 `XxxInvoke`（可选）和 `XxxReturn` 类型
//! 2. 在 `with_invoke_table!` 宏的对应分组中添加一行定义
//! 3. 在 `handler/` 对应模块中实现 `Handler::xxx()` 方法
//! 4. 完成！sender 和 handler dispatch 代码自动生成

mod access_types;
mod audio_input;
mod management;
mod playback;
mod sharing_types;
mod transfer;

pub use super::external_source::*;
pub use access_types::*;
pub use audio_input::*;
pub use management::*;
pub use playback::*;
pub use sharing_types::*;
pub use transfer::*;

use tokio::sync::oneshot::Sender;

use anyhow::Result;

// ============================================================================
// Invoke 调度表宏
// ============================================================================

/// Invoke 调度表
///
/// 统一定义所有 Invoke 变体。添加新 Invoke 只需在此表中新增一行。
/// 自动生成：`Ivk` 枚举、`InvokeSenderTrait`、InvokeSender impl、InvokeHandler dispatch。
///
/// 消费者需 `use lianyin_share::structs::invoke::*;` 以使类型名在作用域内。
///
/// 格式：
/// - `@with_params { [fn_name, Variant, ParamsType, ReturnType], ... }` — 带参数的调用
/// - `@no_params { [fn_name, Variant, ReturnType], ... }` — 无参数的调用
#[macro_export]
macro_rules! with_invoke_table {
    ($cb:ident) => {
        $cb! {
            @with_params {
                [ping, Ping, PingInvoke, PingReturn],
                [report_local_audio_session, ReportLocalAudioSession, ReportLocalAudioSessionInvoke, ()],
                [get_playlist, GetPlaylist, GetPlaylistInvoke, GetPlaylistReturn],
                [delete_playlist, DeletePlaylist, DeletePlaylistInvoke, DeletePlaylistReturn],
                [rename_playlist, RenamePlaylist, RenamePlaylistInvoke, RenamePlaylistReturn],
                [move_zone_workspace_queue, MoveZoneWorkspaceQueue, MoveZoneWorkspaceQueueInvoke, MoveZoneWorkspaceQueueReturn],
                [delete_other_zone_queues, DeleteOtherZoneQueues, DeleteOtherZoneQueuesInvoke, DeleteOtherZoneQueuesReturn],
                [get_musiclist, GetMusiclist, GetMusiclistInvoke, GetMusiclistReturn],
                [get_musiclist_entries, GetMusiclistEntries, GetMusiclistEntriesInvoke, GetMusiclistEntriesReturn],
                [append_musiclist_entry, AppendMusiclistEntry, AppendMusiclistEntryInvoke, AppendMusiclistEntryReturn],
                [remove_musiclist_entry, RemoveMusiclistEntry, RemoveMusiclistEntryInvoke, ()],
                [move_musiclist_entry, MoveMusiclistEntry, MoveMusiclistEntryInvoke, ()],
                [get_music_like_state, GetMusicLikeState, GetMusicLikeStateInvoke, GetMusicLikeStateReturn],
                [set_music_liked, SetMusicLiked, SetMusicLikedInvoke, SetMusicLikedReturn],
                [create_musiclist, CreateMusiclist, CreateMusiclistInvoke, CreateMusiclistReturn],
                [save_playlist_as_musiclist, SavePlaylistAsMusiclist, SavePlaylistAsMusiclistInvoke, SavePlaylistAsMusiclistReturn],
                [update_musiclist, UpdateMusiclist, UpdateMusiclistInvoke, UpdateMusiclistReturn],
                [edit_musiclist_fields, EditMusiclistFields, EditMusiclistFieldsInvoke, ()],
                [delete_musiclist, DeleteMusiclist, DeleteMusiclistInvoke, DeleteMusiclistReturn],
                [export_musiclist_m3u8, ExportMusiclistM3u8, ExportMusiclistM3u8Invoke, ExportMusiclistM3u8Return],
                [scan_musiclist_import_directory, ScanMusiclistImportDirectory, ScanMusiclistImportDirectoryInvoke, ScanMusiclistImportDirectoryReturn],
                [prepare_musiclist_import_file, PrepareMusiclistImportFile, CreateMusiclistImportDraftInvoke, PrepareMusiclistImportFileReturn],
                [create_musiclist_import_draft, CreateMusiclistImportDraft, CreateMusiclistImportDraftInvoke, CreateMusiclistImportDraftReturn],
                [confirm_musiclist_import_draft, ConfirmMusiclistImportDraft, ConfirmMusiclistImportDraftInvoke, ConfirmMusiclistImportDraftReturn],
                [cancel_musiclist_import_draft, CancelMusiclistImportDraft, CancelMusiclistImportDraftInvoke, CancelMusiclistImportDraftReturn],
                [get_library, GetLibrary, GetLibraryInvoke, GetLibraryReturn],
                [get_library_page, GetLibraryPage, GetLibraryPageInvoke, GetLibraryPageReturn],
                [get_local_root_library_scan_page, GetLocalRootLibraryScanPage, GetLocalRootLibraryScanPageInvoke, GetLocalRootLibraryScanPageReturn],
                [set_library_scan_policy, SetLibraryScanPolicy, SetLibraryScanPolicyInvoke, SetLibraryScanPolicyReturn],
                [add_library, AddLibrary, AddLibraryInvoke, AddLibraryReturn],
                [import_cue, ImportCue, ImportCueInvoke, ImportCueReturn],
                [check_external_source, CheckExternalSource, CheckExternalSourceInvoke, CheckExternalSourceReturn],
                [save_external_source, SaveExternalSource, SaveExternalSourceInvoke, ExternalSourceSummary],
                [browse_external_source, BrowseExternalSource, BrowseExternalSourceInvoke, BrowseExternalSourceReturn],
                [remove_external_source, RemoveExternalSource, RemoveExternalSourceInvoke, ()],
                [add_external_library, AddExternalLibrary, AddExternalLibraryInvoke, AddExternalLibraryReturn],
                [update_external_library_auth, UpdateExternalLibraryAuth, UpdateExternalLibraryAuthInvoke, ()],
                [update_external_source_auth, UpdateExternalSourceAuth, UpdateExternalSourceAuthInvoke, ()],
                [remove_library, RemoveLibrary, RemoveLibraryInvoke, RemoveLibraryReturn],
                [rescan_library, RescanLibrary, RescanLibraryInvoke, RescanLibraryReturn],
                [get_root_scan_status, GetRootScanStatus, GetRootScanStatusInvoke, GetRootScanStatusReturn],
                [stop_root_scan, StopRootScan, StopRootScanInvoke, StopRootScanReturn],
                [rescan_all_libraries, RescanAllLibraries, RescanAllLibrariesInvoke, RescanAllLibrariesReturn],
                [get_music, GetMusic, GetMusicInvoke, GetMusicReturn],
                [correct_catalog_position, CorrectCatalogPosition, CorrectCatalogPositionInvoke, CorrectCatalogPositionReturn],
                [get_music_file_detail, GetMusicFileDetail, GetMusicFileDetailInvoke, GetMusicFileDetailReturn],
                [refresh_music_metadata, RefreshMusicMetadata, RefreshMusicMetadataInvoke, RefreshMusicMetadataReturn],
                [get_music_lyrics, GetMusicLyrics, GetMusicLyricsInvoke, GetMusicLyricsReturn],
                [play_music, LianYin, LianYinInvoke, LianYinReturn],
                [save_audio_source, SaveAudioSource, SaveAudioSourceInvoke, SaveAudioSourceReturn],
                [set_audio_source_published, SetAudioSourcePublished, SetAudioSourcePublishedInvoke, ()],
                [list_peer_audio_sources, ListPeerAudioSources, ListPeerAudioSourcesInvoke, ListPeerAudioSourcesReturn],
                [delete_audio_source, DeleteAudioSource, DeleteAudioSourceInvoke, DeleteAudioSourceReturn],
                [play_audio_source, PlayAudioSource, PlayAudioSourceInvoke, PlayAudioSourceReturn],
                [play_resource_file, PlayResourceFile, PlayResourceFileInvoke, PlayResourceFileReturn],
                [play_audio_source_queue, PlayAudioSourceQueue, PlayAudioSourceQueueInvoke, PlayAudioSourceQueueReturn],
                [play_audio_file, PlayAudioFile, PlayAudioFileInvoke, PlayAudioFileReturn],
                [local_audio_receiver, LocalAudioReceiver, LocalAudioReceiverInvoke, LocalAudioReceiverReturn],
                [get_zone_audio_inputs, GetZoneAudioInputs, GetZoneAudioInputsInvoke, GetZoneAudioInputsReturn],
                [get_audio_input, GetAudioInput, GetAudioInputInvoke, GetAudioInputReturn],
                [stop_audio_input, StopAudioInput, StopAudioInputInvoke, StopAudioInputReturn],
                [set_zone_mixing, SetZoneMixing, SetZoneMixingInvoke, SetZoneMixingReturn],
                [set_file_playback_behavior, SetFilePlaybackBehavior, SetFilePlaybackBehaviorInvoke, SetFilePlaybackBehaviorReturn],
                [switch_play_pause_music, SwitchPlayPauseMusic, SwitchPlayPauseMusicInvoke, SwitchPlayPauseMusicReturn],
                [play_zone, PlayZone, PlayZoneInvoke, PlayZoneReturn],
                [pause_zone, PauseZone, PauseZoneInvoke, PauseZoneReturn],
                [stop_zone, StopZone, StopZoneInvoke, StopZoneReturn],
                [prev_music, PrevMusic, PrevMusicInvoke, PrevMusicReturn],
                [next_music, NextMusic, NextMusicInvoke, NextMusicReturn],
                [cycle_playback_loop_mode, CyclePlaybackLoopMode, CyclePlaybackLoopModeInvoke, CyclePlaybackLoopModeReturn],
                [set_playback_order_mode, SetPlaybackOrderMode, SetPlaybackOrderModeInvoke, SetPlaybackOrderModeReturn],
                [set_playback_loop_mode, SetPlaybackLoopMode, SetPlaybackLoopModeInvoke, SetPlaybackLoopModeReturn],
                [play_library, PlayLibrary, PlayLibraryInvoke, PlayLibraryReturn],
                [play_playlist, PlayPlaylist, PlayPlaylistInvoke, PlayPlaylistReturn],
                [play_musiclist, LianYinlist, LianYinlistInvoke, LianYinlistReturn],
                [get_player_state, GetPlayerState, GetPlayerStateInvoke, GetPlayerStateReturn],
                [set_zone_preference, SetZonePreference, SetZonePreferenceInvoke, SetZonePreferenceReturn],
                [get_zone_control_plane_snapshot, GetZoneControlPlaneSnapshot, GetZoneControlPlaneSnapshotInvoke, GetZoneControlPlaneSnapshotReturn],
                [get_zone_sync_snapshot, GetZoneSyncSnapshot, GetZoneSyncSnapshotInvoke, GetZoneSyncSnapshotReturn],
                [get_zone_queues, GetZoneQueues, GetZoneQueuesInvoke, GetZoneQueuesReturn],
                [set_zone_browse_queue, SetZoneBrowseQueue, SetZoneBrowseQueueInvoke, SetZoneBrowseQueueReturn],
                [get_zone_queue_window, GetZoneQueueWindow, GetZoneQueueWindowInvoke, GetZoneQueueWindowReturn],
                [ensure_input_cover, EnsureInputCover, EnsureInputCoverInvoke, EnsureInputCoverReturn],
                [ensure_zone_entry_cover, EnsureZoneEntryCover, EnsureZoneEntryCoverInvoke, EnsureZoneEntryCoverReturn],
                [get_zone_entry_lyrics, GetZoneEntryLyrics, GetZoneEntryLyricsInvoke, GetZoneEntryLyricsReturn],
                [get_zone_playback_snapshot, GetZonePlaybackSnapshot, GetZonePlaybackSnapshotInvoke, GetZonePlaybackSnapshotReturn],
                [control_zone_playback, ControlZonePlayback, ControlZonePlaybackInvoke, ControlZonePlaybackReturn],
                [transfer_zone_playback, TransferZonePlayback, TransferZonePlaybackInvoke, TransferZonePlaybackReturn],
                [get_zone_directory, GetZoneDirectory, GetZoneDirectoryInvoke, GetZoneDirectoryReturn],
                [get_zone_member_details, GetZoneMemberDetails, GetZoneMemberDetailsInvoke, GetZoneMemberDetailsReturn],
                [get_zone_catalog_updates, GetZoneCatalogUpdates, GetZoneCatalogUpdatesInvoke, GetZoneCatalogUpdatesReturn],
                [invite_zone_client, InviteZoneClient, InviteZoneClientInvoke, InviteZoneClientReturn],
                [get_zone_peer_policy, GetZonePeerPolicy, GetZonePeerPolicyInvoke, GetZonePeerPolicyReturn],
                [set_zone_peer_policy, SetZonePeerPolicy, SetZonePeerPolicyInvoke, SetZonePeerPolicyReturn],
                [request_zone_join, RequestZoneJoin, RequestZoneJoinInvoke, RequestZoneJoinReturn],
                [get_zone_join_status, GetZoneJoinStatus, GetZoneJoinStatusInvoke, GetZoneJoinStatusReturn],
                [respond_zone_join, RespondZoneJoin, RespondZoneJoinInvoke, RespondZoneJoinReturn],
                [cancel_zone_join, CancelZoneJoin, CancelZoneJoinInvoke, CancelZoneJoinReturn],
                [set_zone_client_capabilities, SetZoneClientCapabilities, SetZoneClientCapabilitiesInvoke, SetZoneClientCapabilitiesReturn],
                [remove_zone_client, RemoveZoneClient, RemoveZoneClientInvoke, RemoveZoneClientReturn],
                [leave_shared_zone, LeaveSharedZone, LeaveSharedZoneInvoke, LeaveSharedZoneReturn],
                [get_device_zone_join_policy, GetDeviceZoneJoinPolicy, GetDeviceZoneJoinPolicyInvoke, GetDeviceZoneJoinPolicyReturn],
                [get_device_zone_usage, GetDeviceZoneUsage, GetDeviceZoneUsageInvoke, GetDeviceZoneUsageReturn],
                [set_device_zone_join_policy, SetDeviceZoneJoinPolicy, SetDeviceZoneJoinPolicyInvoke, SetDeviceZoneJoinPolicyReturn],
                [set_current_zone, SetCurrentZone, SetCurrentZoneInvoke, SetCurrentZoneReturn],
                [set_zone_view_interests, SetZoneViewInterests, SetZoneViewInterestsInvoke, SetZoneViewInterestsReturn],
                [set_zone_volume, SetZoneVolume, SetZoneVolumeInvoke, SetZoneVolumeReturn],
                [add_device_to_zone, AddDeviceToZone, AddDeviceToZoneInvoke, AddDeviceToZoneReturn],
                [resume_zone_output, ResumeZoneOutput, ResumeZoneOutputInvoke, ResumeZoneOutputReturn],
                [remove_device_from_zone, RemoveDeviceFromZone, RemoveDeviceFromZoneInvoke, RemoveDeviceFromZoneReturn],
                [create_zone, CreateZone, CreateZoneInvoke, CreateZoneReturn],
                [delete_zone, DeleteZone, DeleteZoneInvoke, DeleteZoneReturn],
                [rename_zone, RenameZone, RenameZoneInvoke, RenameZoneReturn],
                [set_device_delay, SetDeviceDelay, SetDeviceDelayInvoke, SetDeviceDelayReturn],
                [set_device_volume_mode, SetDeviceVolumeMode, SetDeviceVolumeModeInvoke, SetDeviceVolumeModeReturn],
                [set_device_enabled, SetDeviceEnabled, SetDeviceEnabledInvoke, SetDeviceEnabledReturn],
                [rename_device, RenameDevice, RenameDeviceInvoke, RenameDeviceReturn],
                [set_device_quality, SetDeviceQuality, SetDeviceQualityInvoke, SetDeviceQualityReturn],
                [claim_device, ClaimDevice, ClaimDeviceInvoke, ClaimDeviceReturn],
                [release_device, ReleaseDevice, ReleaseDeviceInvoke, ReleaseDeviceReturn],
                [force_release_device, ForceReleaseDevice, ForceReleaseDeviceInvoke, ForceReleaseDeviceReturn],
                [set_device_auto_restore, SetDeviceAutoRestore, SetDeviceAutoRestoreInvoke, SetDeviceAutoRestoreReturn],
                [force_revoke_device_sharing, ForceRevokeDeviceSharing, ForceRevokeDeviceSharingInvoke, ForceRevokeDeviceSharingReturn],
                [get_remote_relation_restore_authority, GetRemoteRelationRestoreAuthority, GetRemoteRelationRestoreAuthorityInvoke, GetRemoteRelationRestoreAuthorityReturn],
                [request_remote_claim, RequestRemoteClaim, RequestRemoteClaimInvoke, RequestRemoteClaimReturn],
                [release_remote_claim, ReleaseRemoteClaim, ReleaseRemoteClaimInvoke, ReleaseRemoteClaimReturn],
                [set_assisted_activation_receiving, SetAssistedActivationReceiving, SetAssistedActivationReceivingInvoke, SetAssistedActivationReceivingReturn],
                [set_claim_auto_approve, SetClaimAutoApprove, SetClaimAutoApproveInvoke, SetClaimAutoApproveReturn],
                [respond_hw_occupy_claim, RespondHwOccupyClaim, RespondHwOccupyClaimInvoke, RespondHwOccupyClaimReturn],
                [cancel_remote_claim_request, CancelRemoteClaimRequest, CancelRemoteClaimRequestInvoke, CancelRemoteClaimRequestReturn],
                [seek_music, SeekMusic, SeekMusicInvoke, SeekMusicReturn],
                [system_media_transport, SystemMediaTransport, SystemMediaTransportInvoke, SystemMediaTransportReturn],
                // Zone popup direct-control (卡片局部直控，不经过 authority redirect)
                [zone_popup_play_pause, ZonePopupPlayPause, ZonePopupPlayPauseInvoke, ZonePopupPlayPauseReturn],
                [zone_popup_prev_music, ZonePopupPrevMusic, ZonePopupPrevMusicInvoke, ZonePopupPrevMusicReturn],
                [zone_popup_next_music, ZonePopupNextMusic, ZonePopupNextMusicInvoke, ZonePopupNextMusicReturn],
                [zone_popup_set_volume, ZonePopupSetVolume, ZonePopupSetVolumeInvoke, ZonePopupSetVolumeReturn],
                [list_directory, ListDirectory, ListDirectoryInvoke, ListDirectoryReturn],
                [get_remote_library, GetRemoteLibrary, GetRemoteLibraryInvoke, GetRemoteLibraryReturn],
                [get_remote_output_devices, GetRemoteOutputDevices, GetRemoteOutputDevicesInvoke, GetRemoteOutputDevicesReturn],
                [update_display_name, UpdateDisplayName, UpdateDisplayNameInvoke, UpdateDisplayNameReturn],
                [set_auxiliary_preference, SetAuxiliaryPreference, SetAuxiliaryPreferenceInvoke, SetAuxiliaryPreferenceReturn],
                [get_audio_cache_page, GetAudioCachePage, GetAudioCachePageInvoke, GetAudioCachePageReturn],
                [save_to_library, SaveToLibrary, SaveToLibraryInvoke, SaveToLibraryReturn],
                [set_skip_lossy_upscales, SetSkipLossyUpscales, SetSkipLossyUpscalesInvoke, SetSkipLossyUpscalesReturn],
                [set_audio_retention, SetAudioRetention, SetAudioRetentionInvoke, SetAudioRetentionReturn],
                [set_catalog_update_policy, SetCatalogUpdatePolicy, SetCatalogUpdatePolicyInvoke, SetCatalogUpdatePolicyReturn],
                [cleanup_catalog, CleanupCatalog, CleanupCatalogInvoke, CleanupCatalogReturn],
                [delete_music_resource_file, DeleteMusicResourceFile, DeleteMusicResourceFileInvoke, DeleteMusicResourceFileReturn],
                [clear_db_table, ClearDbTable, ClearDbTableInvoke, ClearDbTableReturn],
                [set_frontend_settings, SetFrontendSettings, SetFrontendSettingsInvoke, SetFrontendSettingsReturn],
                [set_appearance_preferences, SetAppearancePreferences, SetAppearancePreferencesInvoke, SetAppearancePreferencesReturn],
                [set_font_selection, SetFontSelection, SetFontSelectionInvoke, SetFontSelectionReturn],
                [set_display_mode, SetDisplayMode, SetDisplayModeInvoke, SetDisplayModeReturn],
                [set_frame_rate_limit, SetFrameRateLimit, SetFrameRateLimitInvoke, SetFrameRateLimitReturn],
                [set_update_check_enabled, SetUpdateCheckEnabled, SetUpdateCheckEnabledInvoke, SetUpdateCheckEnabledReturn],
                [set_ui_scale, SetUiScale, SetUiScaleInvoke, SetUiScaleReturn],
                [set_desktop_login_autostart, SetDesktopLoginAutostart, SetDesktopLoginAutostartInvoke, SetDesktopLoginAutostartReturn],
                [set_network_preferences, SetNetworkPreferences, SetNetworkPreferencesInvoke, NetworkServicesSettingsStatus],
                [set_enhanced_scan, SetEnhancedScan, SetEnhancedScanInvoke, SetEnhancedScanReturn],
                // 共享功能
                [update_outbound_trust, UpdateOutboundTrust, UpdateOutboundTrustInvoke, ()],
                [update_peer_nickname, UpdatePeerNickname, UpdatePeerNicknameInvoke, ()],
                [update_library_shared, UpdateLibraryShared, UpdateLibrarySharedInvoke, ()],
                [update_musiclist_shared, UpdateMusiclistShared, UpdateMusiclistSharedInvoke, ()],
                [get_remote_shared_musiclists, GetRemoteSharedMusiclists, GetRemoteSharedMusiclistsInvoke, GetRemoteSharedMusiclistsReturn],
                [get_remote_shared_libraries, GetRemoteSharedLibraries, GetRemoteSharedLibrariesInvoke, GetRemoteSharedLibrariesReturn],
                [get_remote_musiclist_detail, GetRemoteMusiclistDetail, GetRemoteMusiclistDetailInvoke, GetRemoteMusiclistDetailReturn],
                [materialize_remote_musiclist_snapshot, MaterializeRemoteMusiclistSnapshot, MaterializeRemoteMusiclistSnapshotInvoke, MaterializeRemoteMusiclistSnapshotReturn],
                [get_remote_library_musics, GetRemoteLibraryMusics, GetRemoteLibraryMusicsInvoke, GetRemoteLibraryMusicsReturn],
                [invalidate_remote_library_read, InvalidateRemoteLibraryRead, InvalidateRemoteLibraryReadInvoke, InvalidateRemoteLibraryReadReturn],
                [fetch_remote_covers, FetchRemoteCovers, FetchRemoteCoversInvoke, FetchRemoteCoversReturn],
                [ensure_covers, EnsureCovers, EnsureCoversInvoke, EnsureCoversReturn],
                [get_remote_song_cover, GetRemoteSongCover, GetRemoteSongCoverInvoke, GetRemoteSongCoverReturn],
                [clone_remote_musiclist, CloneRemoteMusiclist, CloneRemoteMusiclistInvoke, CloneRemoteMusiclistReturn],
                [clone_remote_library, CloneRemoteLibrary, CloneRemoteLibraryInvoke, CloneRemoteLibraryReturn],
                [clone_from_favorite, CloneFromFavorite, CloneFromFavoriteInvoke, CloneFromFavoriteReturn],
                [favorite_remote_musiclist, FavoriteRemoteMusiclist, FavoriteRemoteMusiclistInvoke, FavoriteRemoteMusiclistReturn],
                [favorite_remote_library, FavoriteRemoteLibrary, FavoriteRemoteLibraryInvoke, FavoriteRemoteLibraryReturn],
                [unfavorite_musiclist, UnfavoriteMusiclist, UnfavoriteMusiclistInvoke, ()],
                [sync_favorited_musiclist, SyncFavoritedMusiclist, SyncFavoritedMusiclistInvoke, SyncFavoritedMusiclistReturn],
                [start_catalog_update, StartCatalogUpdate, StartCatalogUpdateInvoke, StartCatalogUpdateReturn],
                [get_catalog_update, GetCatalogUpdate, GetCatalogUpdateInvoke, GetCatalogUpdateReturn],
                [list_catalog_updates, ListCatalogUpdates, ListCatalogUpdatesInvoke, ListCatalogUpdatesReturn],
                [retry_catalog_update, RetryCatalogUpdate, RetryCatalogUpdateInvoke, RetryCatalogUpdateReturn],
                [decide_catalog_update, DecideCatalogUpdate, DecideCatalogUpdateInvoke, DecideCatalogUpdateReturn],
                [cancel_catalog_update, CancelCatalogUpdate, CancelCatalogUpdateInvoke, CancelCatalogUpdateReturn],
                [set_catalog_subscription_auto_update, SetCatalogSubscriptionAutoUpdate, SetCatalogSubscriptionAutoUpdateInvoke, ()],
                [unfavorite_library, UnfavoriteLibrary, UnfavoriteLibraryInvoke, ()],
                [update_sharing_settings, UpdateSharingSettings, UpdateSharingSettingsInvoke, ()],
                // 访问请求功能
                [send_access_request, SendAccessRequest, SendAccessRequestInvoke, SendAccessRequestReturn],
                [cancel_access_request, CancelAccessRequest, CancelAccessRequestInvoke, CancelAccessRequestReturn],
                [approve_access_request, ApproveAccessRequest, ApproveAccessRequestInvoke, ()],
                [reject_access_request, RejectAccessRequest, RejectAccessRequestInvoke, ()],
                [revoke_access, RevokeAccess, RevokeAccessInvoke, ()],
                [relinquish_inbound_access, RelinquishInboundAccess, RelinquishInboundAccessInvoke, RelinquishInboundAccessReturn],
                [block_peer, BlockPeer, BlockPeerInvoke, ()],
                [unblock_peer, UnblockPeer, UnblockPeerInvoke, ()],
                [update_permissions, UpdatePermissions, UpdatePermissionsInvoke, ()],
                [update_network_policy, UpdateNetworkPolicy, UpdateNetworkPolicyInvoke, ()],
                // 双端比对配对
                [initiate_pairing, InitiatePairing, InitiatePairingInvoke, InitiatePairingReturn],
                [get_pairing_status, GetPairingStatus, GetPairingStatusInvoke, GetPairingStatusReturn],
                [confirm_pairing, ConfirmPairing, ConfirmPairingInvoke, ConfirmPairingReturn],
                [continue_pairing, ContinuePairing, ContinuePairingInvoke, ContinuePairingReturn],
                [cancel_pairing, CancelPairing, CancelPairingInvoke, ()],
                // 刮削请求
                [request_scrape, RequestScrape, RequestScrapeInvoke, ()],
                // 直连管理
                [connect_direct, ConnectDirect, ConnectDirectInvoke, ConnectDirectReturn],
                [find_device, FindDevice, FindDeviceInvoke, FindDeviceReturn],
                [cancel_find_device, CancelFindDevice, CancelFindDeviceInvoke, ()],
                [retry_offline_client_probe, RetryOfflineClientProbe, RetryOfflineClientProbeInvoke, RetryOfflineClientProbeReturn],
                [remove_direct_address, RemoveDirectAddress, RemoveDirectAddressInvoke, ()],
                [open_commercial_page, OpenCommercialPage, OpenCommercialPageInvoke, ()],
                [get_commercial_page_url, GetCommercialPageUrl, GetCommercialPageUrlInvoke, String],
                [start_assisted_activation, StartAssistedActivation, StartAssistedActivationInvoke, StartAssistedActivationReturn],
                [cancel_assisted_activation, CancelAssistedActivation, CancelAssistedActivationInvoke, CancelAssistedActivationReturn],
                [prepare_assisted_activation_account, PrepareAssistedActivationAccount, PrepareAssistedActivationAccountInvoke, PrepareAssistedActivationAccountReturn],
                [decide_assisted_activation, DecideAssistedActivation, DecideAssistedActivationInvoke, DecideAssistedActivationReturn],
                [start_commercial_login, StartCommercialLogin, StartCommercialLoginInvoke, StartCommercialLoginReturn],
                [poll_commercial_device_login, PollCommercialDeviceLogin, PollCommercialDeviceLoginInvoke, PollCommercialDeviceLoginReturn],
                [cancel_commercial_device_login, CancelCommercialDeviceLogin, CancelCommercialDeviceLoginInvoke, CancelCommercialDeviceLoginReturn],
                // 分页查询
                [get_library_musics, GetLibraryMusics, GetLibraryMusicsInvoke, GetLibraryMusicsReturn],
                [get_albums, GetAlbums, GetAlbumsInvoke, GetAlbumsReturn],
                [get_artists, GetArtists, GetArtistsInvoke, GetArtistsReturn],
                [get_album_tracks, GetAlbumTracks, GetAlbumTracksInvoke, GetAlbumTracksReturn],
                [get_artist_tracks, GetArtistTracks, GetArtistTracksInvoke, GetArtistTracksReturn],
                [get_list_tracks, GetListTracks, GetListTracksInvoke, GetListTracksReturn],
                [get_playlist_tracks, GetPlaylistTracks, GetPlaylistTracksInvoke, GetPlaylistTracksReturn],
                [get_playlist_track_index, GetPlaylistTrackIndex, GetPlaylistTrackIndexInvoke, GetPlaylistTrackIndexReturn],
                [get_zone_workspace_snapshot, GetZoneWorkspaceSnapshot, GetZoneWorkspaceSnapshotInvoke, GetZoneWorkspaceSnapshotReturn],
                [set_zone_workspace_current_queue, SetZoneWorkspaceCurrentQueue, SetZoneWorkspaceCurrentQueueInvoke, SetZoneWorkspaceCurrentQueueReturn],
                [copy_playlist_visible_order_to_zone, CopyPlaylistVisibleOrderToZone, CopyPlaylistVisibleOrderToZoneInvoke, CopyPlaylistVisibleOrderToZoneReturn],
                [remove_playlist_track, RemovePlaylistTrack, RemovePlaylistTrackInvoke, RemovePlaylistTrackReturn],
                [search_musics, SearchMusics, SearchMusicsInvoke, SearchMusicsReturn],
                [search_albums, SearchAlbums, SearchAlbumsInvoke, SearchAlbumsReturn],
                [search_artists, SearchArtists, SearchArtistsInvoke, SearchArtistsReturn],
                [reorder_playlist, ReorderPlaylist, ReorderPlaylistInvoke, ReorderPlaylistReturn],
                [move_playlist_entry, MovePlaylistEntry, MovePlaylistEntryInvoke, MovePlaylistEntryReturn],
                [add_search_music_to_playlist, AddSearchMusicToPlaylist, AddSearchMusicToPlaylistInvoke, AddSearchMusicToPlaylistReturn],
                [search_remote_musics, SearchRemoteMusics, SearchRemoteMusicsInvoke, SearchRemoteMusicsReturn],
                [search_remote_albums, SearchRemoteAlbums, SearchRemoteAlbumsInvoke, SearchRemoteAlbumsReturn],
                [search_remote_artists, SearchRemoteArtists, SearchRemoteArtistsInvoke, SearchRemoteArtistsReturn],
                [factory_reset, FactoryReset, FactoryResetInvoke, FactoryResetReturn],
                [refresh_current_playback_baseline, RefreshCurrentPlaybackBaseline, RefreshCurrentPlaybackBaselineInvoke, RefreshCurrentPlaybackBaselineReturn],
            }
            @no_params {
                [list_audio_sources, ListAudioSources, ListAudioSourcesReturn],
                [get_local_audio_capture, GetLocalAudioCapture, GetLocalAudioCaptureReturn],
                [get_joined_zones, GetJoinedZones, GetJoinedZonesReturn],
                [get_pending_zone_joins, GetPendingZoneJoins, GetPendingZoneJoinsReturn],
                [ping_all, PingAll, PingAllReturn],
                [get_musiclists_meta, GetMusiclistsMeta, GetMusiclistsReturn],
                [get_playlists_meta, GetPlaylistsMeta, GetPlaylistMetaReturn],
                [enum_output_devices, EnumOutputDevices, ()],
                [refresh_devices, RefreshDevices, ()],
                [audio_output_became_noisy, AudioOutputBecameNoisy, ()],
                [get_all_zones, GetAllZones, GetAllZonesReturn],
                [get_control_authority_snapshot, GetControlAuthoritySnapshot, GetControlAuthoritySnapshotReturn],
                [get_current_playback_control, GetCurrentPlaybackControl, GetCurrentPlaybackControlReturn],
                [get_output_devices, GetOutputDevices, GetOutputDevicesReturn],
                [list_pending_hw_occupy_claims, ListPendingHwOccupyClaims, ListPendingHwOccupyClaimsReturn],
                [get_storage_roots, GetStorageRoots, GetStorageRootsReturn],
                [get_discovery_candidates, GetDiscoveryCandidates, GetDiscoveryCandidatesReturn],
                [get_discovered_clients, GetDiscoveredClients, GetDiscoveredClientsReturn],
                [get_local_identity, GetLocalIdentity, GetLocalIdentityReturn],
                [get_local_pairing_addresses, GetLocalPairingAddresses, GetLocalPairingAddressesReturn],
                [get_db_stats, GetDbStats, GetDbStatsReturn],
                [clear_cover_cache, ClearCoverCache, ClearCoverCacheReturn],
                [clear_audio_cache, ClearAudioCache, ClearAudioCacheReturn],
                [clear_main_library_audio, ClearMainLibraryAudio, ClearAudioCacheReturn],
                [subscribe_control_bar, SubscribeControlBar, SubscribeControlBarReturn],
                [get_frontend_settings, GetFrontendSettings, GetFrontendSettingsReturn],
                [get_desktop_login_autostart_status, GetDesktopLoginAutostartStatus, GetDesktopLoginAutostartStatusReturn],
                [get_network_audio_retention, GetNetworkAudioRetention, GetNetworkAudioRetentionReturn],
                [get_backend_settings, GetBackendSettings, GetBackendSettingsReturn],
                [get_network_services_status, GetNetworkServicesStatus, NetworkServicesSettingsStatus],
                [get_iroh_relay_status, GetIrohRelayStatus, IrohRelayStatus],
                [get_sharing_settings, GetSharingSettings, GetSharingSettingsReturn],
                [get_pending_requests, GetPendingRequests, GetPendingRequestsReturn],
                [get_network_policy, GetNetworkPolicy, GetNetworkPolicyReturn],
                [get_favorited_musiclists, GetFavoritedMusiclists, GetFavoritedMusiclistsReturn],
                [get_local_root_library_scan_snapshots, GetLocalRootLibraryScanSnapshots, GetLocalRootLibraryScanSnapshotsReturn],
                [get_external_sources, GetExternalSources, Vec<ExternalSourceSummary>],
                [get_assisted_activation, GetAssistedActivation, GetAssistedActivationReturn],
                [get_commercial_authorization, GetCommercialAuthorization, GetCommercialAuthorizationReturn],
                [refresh_commercial_authorization, RefreshCommercialAuthorization, RefreshCommercialAuthorizationReturn],
                [get_current_commercial_login, GetCurrentCommercialLogin, GetCurrentCommercialLoginReturn],
                [refresh_current_commercial_login, RefreshCurrentCommercialLogin, RefreshCurrentCommercialLoginReturn],
                [reopen_current_commercial_login, ReopenCurrentCommercialLogin, ReopenCurrentCommercialLoginReturn],
                [start_commercial_device_login, StartCommercialDeviceLogin, StartCommercialDeviceLoginReturn],
                [logout_commercial_platform_session, LogoutCommercialPlatformSession, LogoutCommercialPlatformSessionReturn],
                [start_commercial_trial, StartCommercialTrial, StartCommercialTrialReturn],
                [enable_commercial_current_device, EnableCommercialCurrentDevice, EnableCommercialCurrentDeviceReturn],
                // 防火墙管理
                [fix_firewall, FixFirewall, FixFirewallReturn]
            }
        }
    };
}

// ============================================================================
// 本地生成 Ivk 枚举和 InvokeSenderTrait
// ============================================================================

macro_rules! gen_invoke_core {
    (
        @with_params { $( [$fn_p:ident, $var_p:ident, $param_p:ty, $ret_p:ty] ),* $(,)? }
        @no_params { $( [$fn_n:ident, $var_n:ident, $ret_n:ty] ),* $(,)? }
    ) => {
        type Res<T> = Sender<Result<T>>;

        pub enum Ivk {
            /// In-process UI ordering; never a remote protocol or playback success.
            Sequenced { sequence: u64, request: Box<Ivk> },
            $( $var_p(Res<$ret_p>, $param_p), )*
            $( $var_n(Res<$ret_n>), )*
        }

        #[async_trait::async_trait]
        pub trait InvokeSenderTrait: Send + Sync {
            $( async fn $fn_p(&self, params: $param_p) -> Result<$ret_p>; )*
            $( async fn $fn_n(&self) -> Result<$ret_n>; )*
        }
    };
}

with_invoke_table!(gen_invoke_core);

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use tokio::sync::oneshot;

    use crate::structs::player_state::ZoneTransportPreference;

    use super::{
        AddSearchMusicToPlaylistInvoke, AppendMusiclistEntryInvoke, CreateMusiclistImportDraftInvoke,
        CreateMusiclistImportDraftReturn, ExportMusiclistM3u8Invoke, GetMusicLikeStateInvoke,
        GetMusiclistEntriesInvoke, GetZoneControlPlaneSnapshotInvoke, GetZoneSyncSnapshotInvoke, Ivk,
        MaterializeRemoteMusiclistSnapshotInvoke, MoveMusiclistEntryInvoke, PlaybackAuthorityGuard,
        QueueInsertPosition, RemoveMusiclistEntryInvoke, SetMusicLikedInvoke, SetZonePreferenceInvoke,
        SystemMediaTransportCommand, SystemMediaTransportInvoke,
    };

    #[test]
    fn playlist_import_roundtrip_invoke_keeps_generated_create_variant_and_return_type() {
        let (reply_tx, _reply_rx) = oneshot::channel::<Result<CreateMusiclistImportDraftReturn>>();
        let invoke = Ivk::CreateMusiclistImportDraft(
            reply_tx,
            CreateMusiclistImportDraftInvoke {
                file_path: "synthetic.m3u8".to_string(),
            },
        );

        assert!(matches!(invoke, Ivk::CreateMusiclistImportDraft(..)));
        let source = include_str!("invoke.rs");
        assert_eq!(
            source.matches(concat!("[create_", "musiclist_import_draft,")).count(),
            1
        );
        assert_eq!(
            source.matches(concat!("[confirm_", "musiclist_import_draft,")).count(),
            1
        );
        assert_eq!(
            source.matches(concat!("[cancel_", "musiclist_import_draft,")).count(),
            1
        );
    }

    #[test]
    fn emit_and_invoke_tables_register_public_zone_control_plane_variants() {
        let (set_tx, _set_rx) = oneshot::channel::<Result<super::SetZonePreferenceReturn>>();
        let (snapshot_tx, _snapshot_rx) = oneshot::channel();
        let (authority_tx, _authority_rx) = oneshot::channel();
        let (control_plane_tx, _control_plane_rx) = oneshot::channel();

        let set_mode = Ivk::SetZonePreference(
            set_tx,
            SetZonePreferenceInvoke {
                control_authority_revision: 1,
                zone_id: "zone-a".to_string(),
                preference: crate::structs::player_state::ZonePreference::Transport(ZoneTransportPreference::Pcm),
            },
        );
        let get_snapshot = Ivk::GetZoneSyncSnapshot(
            snapshot_tx,
            GetZoneSyncSnapshotInvoke {
                zone_id: "zone-a".to_string(),
            },
        );
        let get_authority = Ivk::GetControlAuthoritySnapshot(authority_tx);
        let get_control_plane = Ivk::GetZoneControlPlaneSnapshot(control_plane_tx, GetZoneControlPlaneSnapshotInvoke);

        assert!(matches!(set_mode, Ivk::SetZonePreference(..)));
        assert!(matches!(get_snapshot, Ivk::GetZoneSyncSnapshot(..)));
        assert!(matches!(get_authority, Ivk::GetControlAuthoritySnapshot(..)));
        assert!(matches!(get_control_plane, Ivk::GetZoneControlPlaneSnapshot(..)));
    }

    // JUSTIFY(default/T0): constructs only the generated in-memory Invoke variant.
    #[test]
    fn system_media_transport_invoke_table_registers_generated_variant() {
        let (reply_tx, _reply_rx) = oneshot::channel();
        let invoke = Ivk::SystemMediaTransport(
            reply_tx,
            SystemMediaTransportInvoke {
                command_id: uuid::Uuid::now_v7(),
                guard: PlaybackAuthorityGuard {
                    control_authority_revision: 3,
                    target: crate::structs::zone_control::ZoneTarget {
                        zone_id: "zone-a".into(),
                        host_endpoint_id: "5866666666666666666666666666666666666666666666666666666666666666"
                            .parse()
                            .unwrap(),
                    },
                    remote: None,
                    authority_phase: crate::structs::player_state::AuthorityLifecyclePhase::Active,
                },
                command: SystemMediaTransportCommand::Play,
            },
        );
        assert!(matches!(invoke, Ivk::SystemMediaTransport(..)));
    }

    #[test]
    fn remote_musiclist_snapshot_materialize_invoke_is_registered_in_shared_dispatch() {
        let (tx, _rx) = oneshot::channel();
        let invoke = Ivk::MaterializeRemoteMusiclistSnapshot(
            tx,
            MaterializeRemoteMusiclistSnapshotInvoke {
                endpoint_id: "endpoint-a".to_string(),
                musiclist_id: "remote-list-a".to_string(),
            },
        );

        assert!(matches!(invoke, Ivk::MaterializeRemoteMusiclistSnapshot(..)));
    }

    #[test]
    fn export_musiclist_m3u8_invoke_table_registers_generated_variant() {
        let (tx, _rx) = oneshot::channel();
        let invoke = Ivk::ExportMusiclistM3u8(
            tx,
            ExportMusiclistM3u8Invoke {
                musiclist_id: "local-list".to_string(),
                destination_directory: None,
            },
        );

        assert!(matches!(invoke, Ivk::ExportMusiclistM3u8(..)));
    }

    #[test]
    fn music_like_invoke_table_registers_get_and_set_variants() {
        let music_id: crate::structs::music::MusicId = uuid::Uuid::from_u128(1).into();
        let (get_tx, _get_rx) = oneshot::channel();
        let get = Ivk::GetMusicLikeState(
            get_tx,
            GetMusicLikeStateInvoke {
                selection: None,
                music_id: music_id.clone(),
            },
        );
        let (set_tx, _set_rx) = oneshot::channel();
        let set = Ivk::SetMusicLiked(
            set_tx,
            SetMusicLikedInvoke {
                selection: None,
                music_id,
                is_liked: true,
            },
        );

        assert!(matches!(get, Ivk::GetMusicLikeState(..)));
        assert!(matches!(set, Ivk::SetMusicLiked(..)));
    }

    #[test]
    fn search_playlist_add_contract_registers_generated_variant() {
        let (tx, _rx) = oneshot::channel();
        let invoke = Ivk::AddSearchMusicToPlaylist(
            tx,
            AddSearchMusicToPlaylistInvoke {
                source: super::ZoneQueueAddSource::Music {
                    selection: None,
                    music_id: uuid::Uuid::from_u128(1).into(),
                    endpoint_id: Some("endpoint-a".to_string()),
                },
                zone_target: crate::structs::zone_control::ZoneTarget {
                    zone_id: "zone-a".to_string(),
                    host_endpoint_id: crate::structs::zone_control::test_target("").host_endpoint_id,
                },
                remote: None,
                queue_id: "queue-a".to_string(),
                position: QueueInsertPosition::End,
            },
        );

        assert!(matches!(invoke, Ivk::AddSearchMusicToPlaylist(..)));
    }

    #[test]
    fn musiclist_entry_invoke_table_registers_all_variants() {
        let entry_id = crate::structs::music::MusicListEntryId::new();
        let music_id: crate::structs::music::MusicId = uuid::Uuid::from_u128(1).into();
        let (get_tx, _get_rx) = oneshot::channel();
        let (append_tx, _append_rx) = oneshot::channel();
        let (remove_tx, _remove_rx) = oneshot::channel();
        let (move_tx, _move_rx) = oneshot::channel();

        let get = Ivk::GetMusiclistEntries(
            get_tx,
            GetMusiclistEntriesInvoke {
                musiclist_id: "list-a".to_string(),
                offset: 0,
                limit: 50,
            },
        );
        let append = Ivk::AppendMusiclistEntry(
            append_tx,
            AppendMusiclistEntryInvoke {
                selection: None,
                musiclist_id: "list-a".to_string(),
                music_id,
            },
        );
        let remove = Ivk::RemoveMusiclistEntry(
            remove_tx,
            RemoveMusiclistEntryInvoke {
                musiclist_id: "list-a".to_string(),
                entry_id: entry_id.clone(),
            },
        );
        let moved = Ivk::MoveMusiclistEntry(
            move_tx,
            MoveMusiclistEntryInvoke {
                musiclist_id: "list-a".to_string(),
                entry_id,
                target: crate::structs::playlist_order::PlaylistMoveTarget::Head,
            },
        );

        assert!(matches!(get, Ivk::GetMusiclistEntries(..)));
        assert!(matches!(append, Ivk::AppendMusiclistEntry(..)));
        assert!(matches!(remove, Ivk::RemoveMusiclistEntry(..)));
        assert!(matches!(moved, Ivk::MoveMusiclistEntry(..)));
    }
}

impl Ivk {
    /// These operations must reach the playback owner in interaction order.
    /// This classifies intake only; method dispatch remains macro-generated.
    pub fn orders_playback_intake(&self) -> bool {
        match self {
            Self::Sequenced { request, .. } => request.orders_playback_intake(),
            request => matches!(
                request,
                Self::LianYin(..)
                    | Self::LianYinlist(..)
                    | Self::PlayLibrary(..)
                    | Self::PlayPlaylist(..)
                    | Self::PlayResourceFile(..)
                    | Self::ControlZonePlayback(..)
                    | Self::PlayZone(..)
                    | Self::PauseZone(..)
                    | Self::StopZone(..)
                    | Self::SwitchPlayPauseMusic(..)
                    | Self::NextMusic(..)
                    | Self::PrevMusic(..)
                    | Self::SeekMusic(..)
                    | Self::SystemMediaTransport(..)
                    | Self::ZonePopupPlayPause(..)
                    | Self::ZonePopupPrevMusic(..)
                    | Self::ZonePopupNextMusic(..)
            ),
        }
    }
}

/// Shared by frontend event creation and backend direct control entry points.
/// One process-local ordering domain; no timestamps or persisted ordering state.
pub fn next_playback_request_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
