//! # Playback 模块
//!
//! 提供播放控制相关的处理方法。
//!
//! ## 方法列表
//!
//! - [`Handler::switch_play_pause_music`] - 切换播放/暂停状态
//! - [`Handler::prev_music`] - 播放上一曲
//! - [`Handler::next_music`] - 播放下一曲
//! - [`Handler::cycle_playback_loop_mode`] - 切换循环模式
//! - [`Handler::set_playback_order_mode`] - 切换播放顺序
//!
//! ## 播放模式
//!
//! 循环模式与播放顺序分别维护：
//! - 循环模式：列表循环 / 单曲循环 / 播完停止
//! - 播放顺序：顺序 / 随机
//!
//! ## AI 开发者注意事项
//!
//! - 所有播放控制操作都需要通过 `emit_sender` 发送状态变更事件
//! - 使用 `music_player_controller` 与底层播放器交互
//! - 操作前需验证当前播放状态

use lianyin_share::EndpointId;
mod controls;
mod modes;

use anyhow::Result;
use lianyin_share::structs::{
    emit::EmitSenderTrait,
    invoke::{
        PlaybackAuthorityGuard, PlaybackReceipt, SystemMediaTransportCommand, SystemMediaTransportRejectReason,
        ZonePopupNextMusicInvoke, ZonePopupNextMusicReturn, ZonePopupPlayPauseInvoke, ZonePopupPlayPauseReturn,
        ZonePopupPrevMusicInvoke, ZonePopupPrevMusicReturn, ZonePopupSetVolumeInvoke, ZonePopupSetVolumeReturn,
    },
    player_state::{
        AuthorityLifecyclePhase, PlaybackLoopMode, PlaybackState, PlayerState, ZoneControlAuthoritySnapshot,
        ZoneControlAuthorityState, ZoneId,
    },
};
use tracing::debug;

use super::Handler;
use crate::music_player::types::{
    PreciseCommitError, PreciseOperationGrant, PreciseOperationKind, TogglePausePolicy, TogglePlayGrants,
};

#[cfg(test)]
#[derive(Default)]
struct HandlerProjectionTestGate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[cfg(test)]
static HANDLER_PROJECTION_TEST_GATE: std::sync::LazyLock<
    std::sync::Mutex<Option<std::sync::Arc<HandlerProjectionTestGate>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

#[cfg(test)]
struct HandlerProjectionTestGateGuard(std::sync::Arc<HandlerProjectionTestGate>);

#[cfg(test)]
impl HandlerProjectionTestGateGuard {
    fn gate(&self) -> std::sync::Arc<HandlerProjectionTestGate> {
        self.0.clone()
    }
}

#[cfg(test)]
impl Drop for HandlerProjectionTestGateGuard {
    fn drop(&mut self) {
        self.0.release.notify_one();
        let mut slot = HANDLER_PROJECTION_TEST_GATE
            .lock()
            .expect("handler projection test gate lock");
        if slot.as_ref().is_some_and(|gate| std::sync::Arc::ptr_eq(gate, &self.0)) {
            *slot = None;
        }
    }
}

#[cfg(test)]
fn install_handler_projection_test_gate() -> HandlerProjectionTestGateGuard {
    let gate = std::sync::Arc::new(HandlerProjectionTestGate::default());
    let mut slot = HANDLER_PROJECTION_TEST_GATE
        .lock()
        .expect("handler projection test gate lock");
    assert!(slot.is_none(), "handler projection test gate already installed");
    *slot = Some(gate.clone());
    HandlerProjectionTestGateGuard(gate)
}

#[cfg(test)]
pub(super) async fn wait_on_handler_projection_test_gate() {
    let gate = HANDLER_PROJECTION_TEST_GATE
        .lock()
        .expect("handler projection test gate lock")
        .clone();
    let Some(gate) = gate else { return };
    gate.entered.notify_one();
    gate.release.notified().await;
}

fn committed_authority_identity(
    snapshot: Option<&ZoneControlAuthoritySnapshot>,
    guard: &PlaybackAuthorityGuard,
) -> std::result::Result<(), SystemMediaTransportRejectReason> {
    let snapshot = snapshot.ok_or(SystemMediaTransportRejectReason::MissingAuthority)?;
    let (phase, zone_id) = match &snapshot.authority {
        ZoneControlAuthorityState::Active {
            target: lianyin_share::structs::zone_control::ZoneTarget { zone_id, .. },
        } => (AuthorityLifecyclePhase::Active, Some(zone_id.as_str())),
        ZoneControlAuthorityState::Frozen {
            last_target: Some(lianyin_share::structs::zone_control::ZoneTarget { zone_id, .. }),
        } => (AuthorityLifecyclePhase::Frozen, Some(zone_id.as_str())),
        ZoneControlAuthorityState::Frozen { last_target: None } => {
            (AuthorityLifecyclePhase::MissingAfterEstablished, None)
        }
    };
    let Some(_zone_id) = zone_id else {
        return Err(SystemMediaTransportRejectReason::MissingAuthority);
    };
    if snapshot.control_authority_revision != guard.control_authority_revision {
        return Err(SystemMediaTransportRejectReason::StaleRevision);
    }
    if phase != guard.authority_phase {
        return Err(SystemMediaTransportRejectReason::PhaseBlocked);
    }
    if snapshot.authority.target() != Some(&guard.target) {
        return Err(SystemMediaTransportRejectReason::ZoneMismatch);
    }
    Ok(())
}

fn evaluate_system_media_guard(
    snapshot: Option<&ZoneControlAuthoritySnapshot>,
    guard: &PlaybackAuthorityGuard,
    command: &SystemMediaTransportCommand,
) -> std::result::Result<(), SystemMediaTransportRejectReason> {
    committed_authority_identity(snapshot, guard)?;
    let snapshot = snapshot.ok_or(SystemMediaTransportRejectReason::MissingAuthority)?;
    let bypass_summary = matches!(command, SystemMediaTransportCommand::Stop);
    if guard.authority_phase == AuthorityLifecyclePhase::Frozen {
        let allowed = matches!(
            command,
            SystemMediaTransportCommand::Play
                | SystemMediaTransportCommand::Next
                | SystemMediaTransportCommand::SeekTo { .. }
                | SystemMediaTransportCommand::Stop
                | SystemMediaTransportCommand::Toggle
        );
        if !allowed {
            return Err(SystemMediaTransportRejectReason::PhaseBlocked);
        }
    }
    if bypass_summary {
        return Ok(());
    }
    let Some(summary) = snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == guard.target.zone_id)
    else {
        return Err(SystemMediaTransportRejectReason::Unavailable);
    };
    if !summary.is_available {
        return Err(SystemMediaTransportRejectReason::Unavailable);
    }
    if !summary.can_accept_controls {
        return Err(SystemMediaTransportRejectReason::Uncontrollable);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreciseGrantEntryPoint {
    PlaybackPlay,
    PlaybackResume,
    PlaybackSeek,
    PlaybackTrackReplacement,
    MusicPlay,
    LibraryPlay,
    MusiclistPlay,
    PlaylistPlay,
    PlaylistTrackReplacement,
    ZoneLifecycleModeReplacement,
}

pub(crate) struct PreciseGrantIssuer(());

#[derive(Debug, thiserror::Error)]
pub(super) enum ZoneControlNotReady {
    #[error("Zone {0} is not currently available")]
    Unavailable(String),
    #[error("Zone {0} is not currently controllable")]
    Uncontrollable(String),
}

impl PreciseGrantEntryPoint {
    fn operation(self) -> PreciseOperationKind {
        match self {
            Self::PlaybackPlay | Self::MusicPlay | Self::LibraryPlay | Self::MusiclistPlay | Self::PlaylistPlay => {
                PreciseOperationKind::Play
            }
            Self::PlaybackResume => PreciseOperationKind::Resume,
            Self::PlaybackSeek => PreciseOperationKind::Seek,
            Self::PlaybackTrackReplacement | Self::PlaylistTrackReplacement => PreciseOperationKind::TrackReplacement,
            Self::ZoneLifecycleModeReplacement => PreciseOperationKind::ModeReplacement,
        }
    }
}

impl Handler {
    pub(in crate::handler) fn issue_precise_operation_grant(
        &self,
        zone_id: &ZoneId,
        authority_revision: u64,
        entry_point: PreciseGrantEntryPoint,
    ) -> Result<PreciseOperationGrant> {
        let operation = entry_point.operation();
        let grant =
            PreciseOperationGrant::issue(&PreciseGrantIssuer(()), zone_id.clone(), authority_revision, operation);
        match self.music_player_controller.selection_guard() {
            Some(guard) => guard.commit(|| {
                anyhow::ensure!(guard.zone_id == *zone_id, "selection zone mismatch");
                Ok(grant.for_selection(guard.clone()))
            }),
            None => Ok(grant),
        }
    }

    pub(crate) async fn precise_operation_grant(
        &self,
        zone_id: &ZoneId,
        entry_point: PreciseGrantEntryPoint,
    ) -> Result<PreciseOperationGrant> {
        if let Some(guard) = self.music_player_controller.selection_guard() {
            return self.issue_precise_operation_grant(zone_id, guard.authority.revision(), entry_point);
        }
        let bundle = self
            .db
            .get_committed_authority_bundle()?
            .ok_or_else(|| anyhow::anyhow!("precise operation rejected: missing committed authority"))?;
        let authority_zone = bundle
            .snapshot
            .local_zone_id()
            .ok_or_else(|| anyhow::anyhow!("precise operation rejected: missing authority zone"))?;
        anyhow::ensure!(
            authority_zone == zone_id,
            "precise operation rejected: authority zone mismatch"
        );
        self.issue_precise_operation_grant(zone_id, bundle.snapshot.control_authority_revision, entry_point)
    }

    pub(crate) async fn play_with_operation_gate(
        &self,
        zone_id: ZoneId,
        entry_point: PreciseGrantEntryPoint,
    ) -> Result<()> {
        let grant = self.precise_operation_grant(&zone_id, entry_point).await?;
        self.music_player_controller
            .play_with_precise_grant(zone_id, grant)
            .await
    }

    async fn toggle_with_operation_gate(
        &self,
        zone_id: ZoneId,
        authority_revision: u64,
        pause_policy: TogglePausePolicy,
    ) -> Result<()> {
        // Pause stays available if the owner switches state before the toggle arrives.
        let issue = |entry| self.issue_precise_operation_grant(&zone_id, authority_revision, entry);
        let grants: TogglePlayGrants = issue(PreciseGrantEntryPoint::PlaybackPlay)
            .and_then(|play| Ok((play, issue(PreciseGrantEntryPoint::PlaybackResume)?)))
            .map_err(|error| {
                debug!(zone_id, %error, "toggle play authorization unavailable");
                PreciseCommitError::AuthorityUnavailable
            });
        self.music_player_controller
            .toggle_with_operation_grants(zone_id, grants, pause_policy)
            .await
    }

    async fn seek_with_operation_gate(&self, zone_id: ZoneId, position_ms: u64) -> Result<()> {
        let grant = self
            .precise_operation_grant(&zone_id, PreciseGrantEntryPoint::PlaybackSeek)
            .await?;
        self.music_player_controller
            .seek_with_precise_grant(zone_id, position_ms, grant)
            .await
    }

    fn resolved_loop_mode(player_state: &PlayerState) -> PlaybackLoopMode {
        player_state.loop_mode.unwrap_or(PlaybackLoopMode::RepeatQueue)
    }

    pub(crate) fn resolve_playback_action_authority(
        authority: &ZoneControlAuthorityState,
        zone_id: &str,
        action: &str,
        local_endpoint_id: EndpointId,
    ) -> Result<ZoneId> {
        anyhow::ensure!(
            authority
                .target()
                .is_none_or(|target| target.host_endpoint_id == local_endpoint_id),
            "selected Zone is hosted remotely; local playback action is unavailable"
        );
        match authority {
            ZoneControlAuthorityState::Active {
                target: lianyin_share::structs::zone_control::ZoneTarget { zone_id, .. },
            } => Ok(zone_id.clone()),
            ZoneControlAuthorityState::Frozen {
                last_target:
                    Some(lianyin_share::structs::zone_control::ZoneTarget {
                        zone_id: last_zone_id, ..
                    }),
            } if last_zone_id == zone_id => Ok(last_zone_id.clone()),
            ZoneControlAuthorityState::Frozen {
                last_target:
                    Some(lianyin_share::structs::zone_control::ZoneTarget {
                        zone_id: last_zone_id, ..
                    }),
            } => anyhow::bail!(
                "control authority is frozen; {} is limited to last zone {}",
                action,
                last_zone_id
            ),
            ZoneControlAuthorityState::Frozen { last_target: None } => anyhow::bail!(
                "control authority is frozen; {} is unavailable without a last zone",
                action
            ),
        }
    }

    pub(crate) async fn require_control_authority_for_playback_action(
        &self,
        zone_id: &str,
        action: &str,
    ) -> Result<ZoneId> {
        if let Some(guard) = self.music_player_controller.selection_guard() {
            return guard.commit(|| {
                anyhow::ensure!(guard.zone_id == zone_id, "selection zone mismatch");
                Ok(guard.zone_id.clone())
            });
        }
        let authority_snapshot = self.get_control_authority_snapshot().await?;
        Self::resolve_playback_action_authority(
            &authority_snapshot.authority,
            zone_id,
            action,
            authority_snapshot
                .local_endpoint_id
                .ok_or_else(|| anyhow::anyhow!("local authority namespace is missing"))?,
        )
    }

    /// Zone popup 卡片内的上一曲控制，直接作用于请求的 zone。
    #[tracing::instrument(skip_all, fields(zone_id))]
    pub async fn zone_popup_prev_music(&self, params: ZonePopupPrevMusicInvoke) -> Result<ZonePopupPrevMusicReturn> {
        let zone_id = params.zone_id;
        tracing::Span::current().record("zone_id", &zone_id.as_str());
        debug!("Received zone_popup_prev_music request");

        let grant = self
            .direct_control_grant(&zone_id, PreciseGrantEntryPoint::PlaybackTrackReplacement)
            .await?;
        let music_id = self
            .music_player_controller
            .previous_with_precise_grant(zone_id.clone(), grant)
            .await?;

        if let Some(music_id) = music_id {
            debug!(zone_id, music_id = %music_id, "Zone popup previous track");
        } else {
            debug!(zone_id, "Zone popup previous track");
        }

        Ok(PlaybackReceipt::Handled { zone_id })
    }

    /// Zone popup 卡片内的下一曲控制，直接作用于请求的 zone。
    #[tracing::instrument(skip_all, fields(zone_id))]
    pub async fn zone_popup_next_music(&self, params: ZonePopupNextMusicInvoke) -> Result<ZonePopupNextMusicReturn> {
        let zone_id = params.zone_id;
        tracing::Span::current().record("zone_id", &zone_id.as_str());
        debug!("Received zone_popup_next_music request");

        let grant = self
            .direct_control_grant(&zone_id, PreciseGrantEntryPoint::PlaybackTrackReplacement)
            .await?;
        let music_id = self
            .music_player_controller
            .next_with_precise_grant(zone_id.clone(), grant)
            .await?;

        if let Some(music_id) = music_id {
            debug!(zone_id, music_id = %music_id, "Zone popup next track");
        } else {
            debug!(zone_id, "Zone popup next track");
        }

        Ok(PlaybackReceipt::Handled { zone_id })
    }

    async fn direct_control_grant(
        &self,
        zone_id: &ZoneId,
        entry: PreciseGrantEntryPoint,
    ) -> Result<PreciseOperationGrant> {
        let revision = self.prepare_zone_direct_control(zone_id).await?;
        self.issue_precise_operation_grant(zone_id, revision, entry)
    }

    async fn play_direct_control_with_gate(&self, zone_id: ZoneId, entry: PreciseGrantEntryPoint) -> Result<()> {
        let grant = self.direct_control_grant(&zone_id, entry).await?;
        self.music_player_controller
            .play_with_precise_grant(zone_id, grant)
            .await
    }

    async fn seek_direct_control_with_gate(&self, zone_id: ZoneId, position_ms: u64) -> Result<()> {
        let grant = self
            .direct_control_grant(&zone_id, PreciseGrantEntryPoint::PlaybackSeek)
            .await?;
        self.music_player_controller
            .seek_with_precise_grant(zone_id, position_ms, grant)
            .await
    }

    /// 获取指定区域的当前播放状态
    ///
    /// # 参数
    ///
    /// - `params.zone_id` - 播放区域 ID
    ///
    /// # 返回
    ///
    /// 包含完整播放状态信息的 PlayerState（包括当前音乐、播放状态、播放模式等）
    pub async fn get_player_state(
        &self,
        params: lianyin_share::structs::invoke::GetPlayerStateInvoke,
    ) -> Result<lianyin_share::structs::invoke::GetPlayerStateReturn> {
        let zone_id = params.zone_id;
        debug!(zone_id, "Received get_player_state request");
        debug!(zone_id, "Returning player state");
        self.player_state_with_playlist_order_view(zone_id).await
    }

    // ─── Zone Popup Direct-Control Handlers（卡片局部直控，不经过 authority redirect） ───

    /// Zone popup 卡片内的播放/暂停 — 直接操作目标 zone，不经过 authority 重定向。
    /// fail-close: 目标 zone 必须存在于 controller 中且可接受控制。
    #[tracing::instrument(skip_all, fields(zone_id))]
    pub async fn zone_popup_play_pause(&self, params: ZonePopupPlayPauseInvoke) -> Result<ZonePopupPlayPauseReturn> {
        let zone_id = params.zone_id;
        tracing::Span::current().record("zone_id", &zone_id.as_str());
        debug!("Received zone_popup_play_pause for zone {}", zone_id);

        let revision = self.ensure_zone_exists_and_controllable(zone_id.as_str()).await?;
        self.toggle_with_operation_gate(zone_id.clone(), revision, TogglePausePolicy::Allow)
            .await?;
        Ok(PlaybackReceipt::Handled { zone_id })
    }

    /// Zone popup 卡片内的音量调节 — 直接设置目标 zone 音量。
    #[tracing::instrument(skip_all, fields(zone_id, volume))]
    pub async fn zone_popup_set_volume(&self, params: ZonePopupSetVolumeInvoke) -> Result<ZonePopupSetVolumeReturn> {
        let zone_id = params.zone_id;
        let volume = params.volume;
        tracing::Span::current().record("zone_id", &zone_id.as_str());
        tracing::Span::current().record("volume", &volume);
        debug!("Received zone_popup_set_volume for zone {}", zone_id);

        self.ensure_zone_exists_and_controllable(zone_id.as_str()).await?;
        self.music_player_controller.set_volume(zone_id.clone(), volume).await?;
        Ok(PlaybackReceipt::Handled { zone_id })
    }

    /// Validate an explicitly targeted Zone without changing global selection.
    pub(super) async fn prepare_zone_direct_control(&self, zone_id: &str) -> Result<u64> {
        let bundle = self
            .db
            .get_committed_authority_bundle()?
            .ok_or_else(|| anyhow::anyhow!("zone popup track replacement rejected: missing committed authority"))?;
        let (is_available, can_accept_controls, summary_snapshot_version) = {
            let summary = bundle
                .snapshot
                .summaries
                .iter()
                .find(|summary| summary.zone_id == zone_id)
                .ok_or_else(|| anyhow::anyhow!("Zone {} is not in the authority roster", zone_id))?;
            (
                summary.is_available,
                summary.can_accept_controls,
                summary.snapshot_version,
            )
        };
        anyhow::ensure!(is_available, ZoneControlNotReady::Unavailable(zone_id.to_owned()));
        anyhow::ensure!(
            can_accept_controls,
            ZoneControlNotReady::Uncontrollable(zone_id.to_owned())
        );
        let summary_snapshot_version = summary_snapshot_version
            .ok_or_else(|| anyhow::anyhow!("Zone {} authority summary is missing sync snapshot version", zone_id))?;

        let committed_sync = self
            .db
            .get_committed_zone_sync_snapshot(zone_id.to_owned())?
            .ok_or_else(|| anyhow::anyhow!("Zone {} committed sync snapshot is missing", zone_id))?;
        anyhow::ensure!(
            committed_sync.snapshot.zone_id == zone_id,
            "Zone {} sync snapshot targets a different zone",
            zone_id
        );
        anyhow::ensure!(
            committed_sync.snapshot.snapshot_version == summary_snapshot_version,
            "Zone {} sync snapshot is stale",
            zone_id
        );

        Ok(bundle.snapshot.control_authority_revision)
    }

    /// 校验目标 zone 存在于 controller 且可接受控制（zone popup direct-control 专用 gate）。
    pub(crate) async fn ensure_zone_exists_and_controllable(&self, zone_id: &str) -> Result<u64> {
        let zones = self.music_player_controller.get_all_zones().await?;
        if !zones.iter().any(|z| z.id == zone_id) {
            anyhow::bail!("Zone {} not found", zone_id);
        }
        let authority_snapshot = self.get_control_authority_snapshot().await?;
        let summary = authority_snapshot.summaries.iter().find(|s| s.zone_id == zone_id);
        match summary {
            Some(summary) if summary.can_accept_controls => Ok(authority_snapshot.control_authority_revision),
            Some(_) => anyhow::bail!("Zone {} is not currently controllable", zone_id),
            None => anyhow::bail!("Zone {} is not in the authority roster", zone_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use serial_test::serial;
    use std::sync::{Arc, OnceLock};

    use anyhow::Result;
    use ractor::ActorRef;
    use tokio::sync::{
        Mutex as AsyncMutex,
        mpsc::{UnboundedReceiver, unbounded_channel},
    };
    use tokio::time::{Duration, timeout};

    use crate::device_access::DeviceAccessCoordinator;
    use crate::emit_sender::EmitSender;
    use crate::handler::RemoteLibraryReadRuntime;
    use crate::handler::cover_download::CoverDownloadManager;
    use crate::handler::relay::RemoteStreamRelayStore;
    use crate::handler::scrape::ScrapeScheduler;
    use crate::music_player::types::{
        ZoneCurrentPlayerStatePublication, ZoneExactPlaybackSeedPublication, ZoneMessage,
    };
    use crate::music_player::{HermeticPlaybackFixture, MusicPlayerController};
    use crate::pending_requests::PendingRequestStore;
    use crate::queue_working_order::QueueWorkingOrderRuntime;
    use lianyin_share::structs::emit::Emt;
    use lianyin_share::structs::invoke::{
        CyclePlaybackLoopModeInvoke, NextMusicInvoke, PrevMusicInvoke, ZonePopupNextMusicInvoke,
        ZonePopupPlayPauseInvoke, ZonePopupPrevMusicInvoke, ZonePopupSetVolumeInvoke,
    };
    use lianyin_share::structs::player_state::{
        PlaybackLoopMode, PlaybackOrderMode, PlaybackState, PlayerState, QueuePlaybackState, ZoneControlAuthorityState,
        ZoneTransportPreference,
    };
    use uuid::Uuid;

    use super::{Handler, evaluate_system_media_guard, install_handler_projection_test_gate};
    use lianyin_share::structs::invoke::{
        PlaybackAuthorityGuard, SystemMediaTransportCommand, SystemMediaTransportRejectReason,
    };
    use lianyin_share::structs::player_state::{
        AuthorityLifecyclePhase, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot,
    };

    fn system_media_transport_snapshot(
        phase: AuthorityLifecyclePhase,
        available: bool,
        controllable: bool,
    ) -> ZoneControlAuthoritySnapshot {
        let authority = match phase {
            AuthorityLifecyclePhase::Active => ZoneControlAuthorityState::Active {
                target: crate::test_harness::zone_target("zone-a".to_string()),
            },
            AuthorityLifecyclePhase::Frozen => ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::test_harness::zone_target("zone-a".to_string())),
            },
            _ => ZoneControlAuthorityState::Frozen { last_target: None },
        };
        ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::test_harness::zone_target("").host_endpoint_id),
            control_authority_revision: 7,
            authority,
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: controllable,
                is_available: available,
            }],
        }
    }

    fn system_media_transport_guard(phase: AuthorityLifecyclePhase) -> PlaybackAuthorityGuard {
        PlaybackAuthorityGuard {
            control_authority_revision: 7,
            target: crate::test_harness::zone_target("zone-a"),
            remote: None,
            authority_phase: phase,
        }
    }

    // JUSTIFY(default/T0): complete authority decision matrix is pure value logic.
    #[test]
    fn system_media_transport_guard_covers_stable_reasons_and_phase_command_matrix() {
        let active = system_media_transport_snapshot(AuthorityLifecyclePhase::Active, true, true);
        let guard = system_media_transport_guard(AuthorityLifecyclePhase::Active);
        assert_eq!(
            evaluate_system_media_guard(None, &guard, &SystemMediaTransportCommand::Play),
            Err(SystemMediaTransportRejectReason::MissingAuthority)
        );
        let mut stale = guard.clone();
        stale.control_authority_revision = 6;
        assert_eq!(
            evaluate_system_media_guard(Some(&active), &stale, &SystemMediaTransportCommand::Play),
            Err(SystemMediaTransportRejectReason::StaleRevision)
        );
        let mut wrong_zone = guard.clone();
        wrong_zone.target.zone_id = "zone-b".to_string();
        assert_eq!(
            evaluate_system_media_guard(Some(&active), &wrong_zone, &SystemMediaTransportCommand::Play),
            Err(SystemMediaTransportRejectReason::ZoneMismatch)
        );
        let unavailable = system_media_transport_snapshot(AuthorityLifecyclePhase::Active, false, true);
        assert_eq!(
            evaluate_system_media_guard(Some(&unavailable), &guard, &SystemMediaTransportCommand::Play),
            Err(SystemMediaTransportRejectReason::Unavailable)
        );
        let uncontrollable = system_media_transport_snapshot(AuthorityLifecyclePhase::Active, true, false);
        assert_eq!(
            evaluate_system_media_guard(Some(&uncontrollable), &guard, &SystemMediaTransportCommand::Play),
            Err(SystemMediaTransportRejectReason::Uncontrollable)
        );

        let frozen = system_media_transport_snapshot(AuthorityLifecyclePhase::Frozen, false, false);
        let frozen_guard = system_media_transport_guard(AuthorityLifecyclePhase::Frozen);
        for command in [
            SystemMediaTransportCommand::Pause,
            SystemMediaTransportCommand::Previous,
        ] {
            assert_eq!(
                evaluate_system_media_guard(Some(&frozen), &frozen_guard, &command),
                Err(SystemMediaTransportRejectReason::PhaseBlocked)
            );
        }
        assert_eq!(
            evaluate_system_media_guard(Some(&frozen), &frozen_guard, &SystemMediaTransportCommand::Toggle),
            Err(SystemMediaTransportRejectReason::Unavailable)
        );
        assert_eq!(
            evaluate_system_media_guard(Some(&frozen), &frozen_guard, &SystemMediaTransportCommand::Stop),
            Ok(())
        );

        let missing_target =
            system_media_transport_snapshot(AuthorityLifecyclePhase::MissingAfterEstablished, true, true);
        let mut stale_missing_guard = system_media_transport_guard(AuthorityLifecyclePhase::Frozen);
        stale_missing_guard.control_authority_revision = 6;
        assert_eq!(
            evaluate_system_media_guard(
                Some(&missing_target),
                &stale_missing_guard,
                &SystemMediaTransportCommand::Play
            ),
            Err(SystemMediaTransportRejectReason::MissingAuthority)
        );
        let wrong_phase_missing_guard = system_media_transport_guard(AuthorityLifecyclePhase::Active);
        assert_eq!(
            evaluate_system_media_guard(
                Some(&missing_target),
                &wrong_phase_missing_guard,
                &SystemMediaTransportCommand::Play
            ),
            Err(SystemMediaTransportRejectReason::MissingAuthority)
        );
        let frozen_available = system_media_transport_snapshot(AuthorityLifecyclePhase::Frozen, true, true);
        assert_eq!(
            evaluate_system_media_guard(
                Some(&frozen_available),
                &frozen_guard,
                &SystemMediaTransportCommand::Toggle
            ),
            Ok(())
        );
    }

    fn handler_test_lock() -> &'static AsyncMutex<()> {
        static LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| AsyncMutex::new(()))
    }

    struct HandlerTestContext {
        handler: Handler,
        playback: Option<HermeticPlaybackFixture>,
        _temp_dir: tempfile::TempDir,
        previous_global_db: Option<crate::db::AppDb>,
        emit_receiver: UnboundedReceiver<Emt>,
    }

    impl HandlerTestContext {
        async fn new(name: &str) -> Self {
            // T2: real Handler/Zone/committed DB, but no physical device discovery.
            let temp_dir = tempfile::Builder::new().prefix(name).tempdir().unwrap();
            let db = crate::db::AppDb::new_for_test(temp_dir.path()).unwrap();
            let previous_global_db = {
                let mut guard = crate::db::APP_DB.lock().expect("APP_DB Mutex poisoned");
                std::mem::replace(&mut *guard, Some(db.clone()))
            };
            let endpoint_server = crate::test_harness::handler_endpoint(&db, !cfg!(feature = "local-preview")).await;
            let (emt_tx, emt_rx) = unbounded_channel();
            let emit_sender = Arc::new(EmitSender { emt_tx });
            let playback = HermeticPlaybackFixture::spawn_with_live_zones().await.unwrap();
            let music_player_controller = playback.controller();
            music_player_controller
                .set_emit_sender(emit_sender.clone())
                .await
                .unwrap();
            let handler = Handler::new(
                db.clone(),
                endpoint_server.clone(),
                endpoint_server
                    .as_ref()
                    .map(|server| crate::lifecycle::network::NetworkRuntimeCell::active(server.clone(), 0))
                    .unwrap_or_else(crate::lifecycle::network::NetworkRuntimeCell::disabled),
                db.get_auth_identity().unwrap().public_key.to_string(),
                endpoint_server.as_ref().map_or(0, |server| server.owner_epoch()),
                emit_sender.clone(),
                music_player_controller,
                QueueWorkingOrderRuntime::new(),
                Arc::new(DeviceAccessCoordinator::new()),
                RemoteStreamRelayStore::new(),
                PendingRequestStore::new(),
                ScrapeScheduler::disabled_for_tests(db, emit_sender.clone()),
                Arc::new(CoverDownloadManager::new(emit_sender)),
                RemoteLibraryReadRuntime::default(),
                crate::handler::new_lyrics_auth_epoch_runtime(),
            );
            Self {
                handler,
                playback: Some(playback),
                _temp_dir: temp_dir,
                previous_global_db,
                emit_receiver: emt_rx,
            }
        }

        async fn create_zone(&self, id: &str) -> String {
            let zone_id = format!("{id}-{}", Uuid::now_v7());
            self.handler
                .music_player_controller
                .create_zone(Some(&zone_id), &format!("Zone {id}"), Vec::new())
                .await
                .unwrap();
            zone_id
        }

        async fn own_queues(&self, zone_id: &str, queues: &[&str]) -> Result<()> {
            self.handler
                .db
                .save_zone_config(lianyin_share::structs::player_state::ZoneConfig {
                    mixing: Default::default(),
                    output_levels: Default::default(),
                    output_channels: Default::default(),
                    output_device_names: Default::default(),
                    id: zone_id.into(),
                    name: zone_id.into(),
                    device_ids: Vec::new(),
                    remote_device_relations: Vec::new(),
                    collaboration: Default::default(),
                    transport_preference: ZoneTransportPreference::Raw,
                    source_preference: Default::default(),
                    volume: 1.0,
                    loop_mode: PlaybackLoopMode::RepeatQueue,
                    playback_position: None,
                    playback_state: PlaybackState::Stopped,
                    play_cursor: None,
                    workspace_state: None,
                    sort_order: 0,
                    manual_delay_ms: 0.0,
                })?;
            for queue in queues {
                self.handler
                    .queue_working_order_runtime
                    .add_workspace_queue(zone_id.into(), (*queue).into(), false)
                    .await;
            }
            self.handler.persist_zone_workspace_state(zone_id).await
        }

        async fn seed_active_authority(&self, zone_id: &str) {
            self.handler
                .music_player_controller
                .set_current_zone(zone_id.to_string())
                .await
                .unwrap();
            assert_eq!(
                self.handler
                    .music_player_controller
                    .get_current_zone_id()
                    .await
                    .unwrap(),
                zone_id
            );
            self.handler
                .build_and_persist_control_authority_snapshot_with_authority(ZoneControlAuthorityState::Active {
                    target: crate::test_harness::zone_target(zone_id.to_string()),
                })
                .await
                .unwrap();
        }

        async fn make_zone_controllable_for_handler_fixture(&self, zone_id: &str) {
            let seed = self
                .handler
                .music_player_controller
                .get_zone_startup_playback_seed(zone_id.to_string())
                .await
                .expect("zone seed");
            let mut bundle = self
                .handler
                .db
                .get_committed_authority_bundle()
                .expect("authority bundle read")
                .expect("authority bundle");
            let summary = bundle
                .snapshot
                .summaries
                .iter_mut()
                .find(|summary| summary.zone_id == zone_id)
                .expect("zone authority summary");
            summary.can_accept_controls = true;
            summary.is_available = true;
            summary.snapshot_version = Some(seed.committed_sync.snapshot.snapshot_version);
            bundle
                .committed_zone_versions
                .insert(zone_id.to_string(), seed.committed_sync.snapshot.snapshot_version);
            self.handler
                .db
                .save_committed_zone_sync_snapshot(&seed.committed_sync)
                .expect("zone sync snapshot write");
            self.handler
                .db
                .save_committed_authority_bundle(&bundle)
                .expect("authority bundle write");
        }

        async fn stop_zone_actor(&self, zone_id: &str) {
            let zone = ActorRef::<ZoneMessage>::where_is(format!("zone_{zone_id}"))
                .expect("zone actor available for routing fixture");
            zone.stop_and_wait(None, Some(Duration::from_secs(2)))
                .await
                .expect("zone actor stopped");
        }

        async fn recv_player_state_changed(&mut self) -> Result<PlayerState> {
            loop {
                let message = timeout(Duration::from_secs(2), self.emit_receiver.recv())
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("emit channel closed before PlayerStateChanged"))?;
                if let Emt::PlayerStateChanged(player_state) = message {
                    return Ok(player_state);
                }
            }
        }

        async fn cleanup(mut self) {
            self.playback
                .take()
                .expect("playback fixture")
                .shutdown()
                .await
                .unwrap();
        }
    }

    impl Drop for HandlerTestContext {
        fn drop(&mut self) {
            *crate::db::APP_DB.lock().expect("APP_DB Mutex poisoned") = self.previous_global_db.take();
        }
    }

    #[test]
    #[serial]
    fn resolved_loop_mode_defaults_without_explicit_field() {
        let state = PlayerState::default();

        assert_eq!(Handler::resolved_loop_mode(&state), PlaybackLoopMode::RepeatQueue);
    }

    #[test]
    #[serial]
    fn resolved_loop_mode_prefers_explicit_field() {
        let state = PlayerState {
            loop_mode: Some(PlaybackLoopMode::OneShotQueue),
            ..Default::default()
        };

        assert_eq!(Handler::resolved_loop_mode(&state), PlaybackLoopMode::OneShotQueue);
    }

    #[test]
    #[serial]
    fn frozen_playback_action_accepts_matching_last_zone() {
        let authority = ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::test_harness::zone_target("zone-a".to_string())),
        };

        assert_eq!(
            Handler::resolve_playback_action_authority(
                &authority,
                "zone-a",
                "resume",
                crate::test_harness::zone_target("").host_endpoint_id
            )
            .unwrap(),
            "zone-a"
        );
    }

    #[test]
    #[serial]
    fn active_playback_action_routes_to_authority_zone() {
        let authority = ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target("zone-a".to_string()),
        };

        assert_eq!(
            Handler::resolve_playback_action_authority(
                &authority,
                "zone-b",
                "resume",
                crate::test_harness::zone_target("").host_endpoint_id
            )
            .unwrap(),
            "zone-a"
        );
    }

    #[test]
    #[serial]
    fn frozen_playback_action_rejects_non_last_zone() {
        let authority = ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::test_harness::zone_target("zone-a".to_string())),
        };

        let error = Handler::resolve_playback_action_authority(
            &authority,
            "zone-b",
            "resume",
            crate::test_harness::zone_target("").host_endpoint_id,
        )
        .unwrap_err();
        assert!(error.to_string().contains("last zone zone-a"));
    }

    #[test]
    #[serial]
    fn frozen_playback_action_rejects_without_last_zone() {
        let authority = ZoneControlAuthorityState::Frozen { last_target: None };

        let error = Handler::resolve_playback_action_authority(
            &authority,
            "zone-a",
            "seek",
            crate::test_harness::zone_target("").host_endpoint_id,
        )
        .unwrap_err();
        assert!(error.to_string().contains("without a last zone"));
    }

    // T2: repeated target-value settings preserve the real committed queue order.
    #[tokio::test]
    async fn cli_playback_setting_shuffle_twice_preserves_committed_order() {
        use crate::music_player::types::ZoneStartupRestoreInput;
        use lianyin_share::structs::invoke::SetPlaybackOrderModeInvoke;
        use lianyin_share::structs::music::{Music, MusicMeta};
        use lianyin_share::structs::music_list::{ListKind, MusicList};
        use lianyin_share::structs::query::PlayCursor;
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("cli-set-order").await;
        let result: Result<()> = async {
            let zone_id = context.create_zone("zone-a").await;
            let queue = MusicList {
                id: "cli-order-queue".into(),
                kind: ListKind::Queue,
                ..Default::default()
            };
            let music_ids: Vec<_> = (1..=3).map(|id| Uuid::from_u128(id).into()).collect();
            context.handler.db.batch_insert_music(
                music_ids
                    .iter()
                    .cloned()
                    .map(|id| Music {
                        meta: MusicMeta {
                            id,
                            ..Default::default()
                        },
                        ..Default::default()
                    })
                    .collect(),
            )?;
            context.handler.db.create_music_list_tx(&queue, &music_ids)?;
            context.handler.db.ensure_queue_working_order_initialized(&queue.id)?;
            context.own_queues(&zone_id, &[&queue.id]).await?;
            let entries = context.handler.db.get_list_entry_ids(&queue.id)?;
            let zone = ActorRef::<ZoneMessage>::where_is(format!("zone_{zone_id}")).expect("test zone is registered");
            let input = ZoneStartupRestoreInput {
                music_list: Some(queue.clone()),
                play_cursor: Some(PlayCursor::ExplicitEntry {
                    entry_id: entries[0].clone(),
                }),
                loop_mode: PlaybackLoopMode::RepeatQueue,
                playback_order_mode: PlaybackOrderMode::Sequential,
                playback_hint: PlaybackState::Stopped,
                volume: 1.0,
                position: None,
            };
            ractor::call!(zone, |reply| ZoneMessage::ReconcileStartup { input, reply })??;
            context.seed_active_authority(&zone_id).await;
            context.make_zone_controllable_for_handler_fixture(&zone_id).await;
            let gate_guard = install_handler_projection_test_gate();
            let gate = gate_guard.gate();
            let set_shuffle = async {
                context
                    .handler
                    .set_playback_order_mode(SetPlaybackOrderModeInvoke {
                        guard: crate::test_harness::current_playback_guard(&context.handler.db),
                        queue_id: queue.id.clone(),
                        expected_version: context
                            .handler
                            .db
                            .query_zone_queue_window(&queue.id, 0, 0, None)?
                            .read_version,
                        mode: PlaybackOrderMode::Shuffle,
                    })
                    .await
            };
            let change_loop_before_projection = async {
                gate.entered.notified().await;
                let meta = context.handler.db.get_queue_working_order_meta(&queue.id)?;
                let state = context.handler.db.get_queue_playback_state(&queue.id)?;
                let entries = context.handler.db.query_queue_working_order_tracks(&queue.id, 0, 10)?.0;
                context
                    .handler
                    .music_player_controller
                    .set_playback_loop_mode(zone_id.clone(), PlaybackLoopMode::OneShotQueue)
                    .await?;
                // The snapshot is an Actor mailbox fence: the old runtime has
                // saved its loop setting before the committed order is projected.
                let runtime = context
                    .handler
                    .music_player_controller
                    .get_player_state_snapshot(zone_id.clone())
                    .await?;
                let after_loop = context.handler.db.get_queue_playback_state(&queue.id)?;
                let meta_after_loop = context.handler.db.get_queue_working_order_meta(&queue.id)?;
                let order_after_loop = context.handler.db.query_queue_working_order_tracks(&queue.id, 0, 10)?.0;
                gate.release.notify_one();
                Ok::<_, anyhow::Error>((
                    meta,
                    state,
                    entries,
                    runtime,
                    after_loop,
                    meta_after_loop,
                    order_after_loop,
                ))
            };
            let (first, (meta, state, entries, runtime, after_loop, meta_after_loop, order_after_loop)) =
                timeout(Duration::from_secs(5), async {
                    tokio::try_join!(set_shuffle, change_loop_before_projection)
                })
                .await??;
            drop(gate_guard);
            assert_eq!(first.receipt.queue.target.zone_id, zone_id);
            assert!(first.receipt.result?.changed);
            assert_eq!(runtime.loop_mode, Some(PlaybackLoopMode::OneShotQueue));
            assert_eq!(runtime.playback_order_mode, Some(PlaybackOrderMode::Shuffle));
            let committed = state.as_ref().expect("committed Queue playback state");
            assert_eq!(committed.order_mode, PlaybackOrderMode::Shuffle);
            assert!(committed.shuffle_seed.is_some());
            assert!(committed.shuffle_base_kind.is_some());
            assert_eq!(
                after_loop, state,
                "an unrelated Actor save must preserve the committed Shuffle state"
            );
            assert_eq!(meta_after_loop, meta);
            assert_eq!(
                order_after_loop.iter().map(|entry| &entry.entry_id).collect::<Vec<_>>(),
                entries.iter().map(|entry| &entry.entry_id).collect::<Vec<_>>()
            );
            assert_eq!(context.handler.db.get_queue_playback_state(&queue.id)?, state);
            assert_eq!(context.handler.db.get_queue_working_order_meta(&queue.id)?, meta);
            let second = context
                .handler
                .set_playback_order_mode(SetPlaybackOrderModeInvoke {
                    guard: crate::test_harness::current_playback_guard(&context.handler.db),
                    queue_id: queue.id.clone(),
                    expected_version: context
                        .handler
                        .db
                        .query_zone_queue_window(&queue.id, 0, 0, None)?
                        .read_version,
                    mode: PlaybackOrderMode::Shuffle,
                })
                .await?;
            assert!(!second.receipt.result?.changed);
            assert_eq!(context.handler.db.get_queue_working_order_meta(&queue.id)?, meta);
            assert_eq!(context.handler.db.get_queue_playback_state(&queue.id)?, state);
            assert_eq!(
                context
                    .handler
                    .db
                    .query_queue_working_order_tracks(&queue.id, 0, 10)?
                    .0
                    .iter()
                    .map(|entry| &entry.entry_id)
                    .collect::<Vec<_>>(),
                entries.iter().map(|entry| &entry.entry_id).collect::<Vec<_>>()
            );
            assert_eq!(
                context
                    .handler
                    .music_player_controller
                    .get_player_state_snapshot(zone_id)
                    .await?
                    .playback_order_mode,
                Some(PlaybackOrderMode::Shuffle)
            );
            Ok(())
        }
        .await;
        context.cleanup().await;
        result.unwrap();
    }

    // T2: explicit settings and GUI cycling share the real Zone's loop mode.
    #[tokio::test]
    async fn cli_playback_loop_setting_is_idempotent_and_gui_cycle_continues_from_it() {
        use lianyin_share::structs::invoke::{PlaybackReceipt, SetPlaybackLoopModeInvoke};

        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("cli-set-loop").await;
        let result: Result<()> = async {
            let zone_id = context.create_zone("zone-a").await;
            context.seed_active_authority(&zone_id).await;
            context.make_zone_controllable_for_handler_fixture(&zone_id).await;

            for _ in 0..2 {
                let receipt = context
                    .handler
                    .set_playback_loop_mode(SetPlaybackLoopModeInvoke {
                        guard: crate::test_harness::current_playback_guard(&context.handler.db),
                        mode: PlaybackLoopMode::RepeatOne,
                    })
                    .await?;
                assert_eq!(
                    receipt,
                    PlaybackReceipt::Handled {
                        zone_id: zone_id.clone()
                    }
                );
                assert_eq!(
                    context
                        .handler
                        .music_player_controller
                        .get_player_state_snapshot(zone_id.clone())
                        .await?
                        .loop_mode,
                    Some(PlaybackLoopMode::RepeatOne),
                    "setting the same mode twice must not cycle it"
                );
            }

            assert_eq!(
                context
                    .handler
                    .cycle_playback_loop_mode(CyclePlaybackLoopModeInvoke {
                        guard: crate::test_harness::current_playback_guard(&context.handler.db),
                    })
                    .await?,
                PlaybackReceipt::Handled {
                    zone_id: zone_id.clone()
                }
            );
            assert_eq!(
                context
                    .handler
                    .music_player_controller
                    .get_player_state_snapshot(zone_id)
                    .await?
                    .loop_mode,
                Some(PlaybackLoopMode::OneShotQueue)
            );
            Ok(())
        }
        .await;
        context.cleanup().await;
        result.unwrap();
    }

    // T2: real Handler, queue DB and Zone must agree across a queue switch; pure
    // state tests cannot detect an unbound controller mutation. Existing hermetic
    // fixture owns shutdown; Notify fixes the interleaving without timing sleeps.
    #[tokio::test]
    async fn late_queue_order_toggle_preserves_new_queue() {
        use crate::music_player::types::ZoneStartupRestoreInput;
        use lianyin_share::structs::invoke::SetPlaybackOrderModeInvoke;
        use lianyin_share::structs::music_list::{ListKind, MusicList};
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("queue-order-continuation").await;
        let result: Result<()> = async {
            let zone_id = context.create_zone("zone-a").await;
            let controller = &context.handler.music_player_controller;
            let queue_a = MusicList {
                id: "queue-a".into(),
                kind: ListKind::Queue,
                ..Default::default()
            };
            let queue_b = MusicList {
                id: "queue-b".into(),
                kind: ListKind::Queue,
                ..Default::default()
            };
            for queue in [&queue_a, &queue_b] {
                context.handler.db.create_music_list(queue)?;
                context.handler.db.ensure_queue_working_order_initialized(&queue.id)?;
            }
            let music_ids = vec![Uuid::from_u128(1).into(), Uuid::from_u128(2).into()];
            context.handler.db.batch_insert_music(
                music_ids
                    .iter()
                    .cloned()
                    .map(|id| lianyin_share::structs::music::Music {
                        meta: lianyin_share::structs::music::MusicMeta {
                            id,
                            ..Default::default()
                        },
                        ..Default::default()
                    })
                    .collect(),
            )?;
            context.handler.db.list_music_append("queue-a", &music_ids)?;
            context.handler.db.list_music_append("queue-b", &music_ids)?;
            context.handler.db.reset_queue_working_order_to_baseline("queue-b")?;
            context.handler.db.upsert_queue_playback_state(&QueuePlaybackState {
                queue_id: "queue-b".into(),
                ..Default::default()
            })?;
            context.own_queues(&zone_id, &[&queue_a.id, &queue_b.id]).await?;
            let zone = ActorRef::<ZoneMessage>::where_is(format!("zone_{zone_id}")).expect("test zone is registered");
            let input = ZoneStartupRestoreInput {
                music_list: Some(queue_a),
                play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                    entry_id: context.handler.db.get_list_entry_ids("queue-a")?[0].clone(),
                }),
                loop_mode: PlaybackLoopMode::RepeatQueue,
                playback_order_mode: PlaybackOrderMode::Sequential,
                playback_hint: PlaybackState::Stopped,
                volume: 1.0,
                position: None,
            };
            ractor::call!(zone, |reply| ZoneMessage::ReconcileStartup { input, reply })??;
            context.seed_active_authority(&zone_id).await;
            context.make_zone_controllable_for_handler_fixture(&zone_id).await;
            let gate_guard = install_handler_projection_test_gate();
            let gate = gate_guard.gate();
            let continuation = async {
                let outcome = context
                    .handler
                    .set_playback_order_mode(SetPlaybackOrderModeInvoke {
                        guard: crate::test_harness::current_playback_guard(&context.handler.db),
                        queue_id: "queue-a".into(),
                        expected_version: context
                            .handler
                            .db
                            .query_zone_queue_window("queue-a", 0, 0, None)?
                            .read_version,
                        mode: PlaybackOrderMode::Shuffle,
                    })
                    .await?;
                assert!(outcome.receipt.result?.changed);
                Ok::<_, anyhow::Error>(())
            };
            let switch_queue = async {
                gate.entered.notified().await;
                // Restore B's real queue projection without opening an audio
                // source: this test protects order publication, not playback.
                let zone = ActorRef::<ZoneMessage>::where_is(format!("zone_{zone_id}"))
                    .expect("queue owner remains available");
                let input = ZoneStartupRestoreInput {
                    music_list: Some(queue_b),
                    play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                        entry_id: context.handler.db.get_list_entry_ids("queue-b")?[0].clone(),
                    }),
                    loop_mode: PlaybackLoopMode::RepeatQueue,
                    playback_order_mode: PlaybackOrderMode::Sequential,
                    playback_hint: PlaybackState::Stopped,
                    volume: 1.0,
                    position: None,
                };
                ractor::call!(zone, |reply| ZoneMessage::ReconcileStartup { input, reply })??;
                let before = controller.get_player_state_snapshot(zone_id.clone()).await?;
                let order = controller.get_queue_runtime_order_for_test(zone_id.clone()).await?;
                let persisted = context.handler.db.get_queue_playback_state("queue-b")?;
                assert!(persisted.is_some(), "B playback state must exist");
                let working = context
                    .handler
                    .db
                    .query_queue_working_order_tracks("queue-b", 0, u32::MAX)?
                    .0
                    .into_iter()
                    .map(|entry| entry.entry_id)
                    .collect::<Vec<_>>();
                assert_eq!(working.len(), 2);
                gate.release.notify_one();
                Ok::<_, anyhow::Error>((before, order, persisted, working))
            };
            let (_, (before, order, persisted, working)) = timeout(Duration::from_secs(5), async {
                tokio::try_join!(continuation, switch_queue)
            })
            .await??;
            let after = controller.get_player_state_snapshot(zone_id.clone()).await?;
            assert_eq!(after.music_list_id.as_deref(), Some("queue-b"));
            assert_eq!(after.playback_order_mode, before.playback_order_mode);
            assert_eq!(after.play_cursor, before.play_cursor);
            assert_eq!(controller.get_queue_runtime_order_for_test(zone_id).await?, order);
            assert_eq!(context.handler.db.get_queue_playback_state("queue-b")?, persisted);
            assert_eq!(
                context
                    .handler
                    .db
                    .query_queue_working_order_tracks("queue-b", 0, u32::MAX)?
                    .0
                    .into_iter()
                    .map(|entry| entry.entry_id)
                    .collect::<Vec<_>>(),
                working
            );
            Ok(())
        }
        .await;
        context.cleanup().await;
        result.unwrap();
    }

    #[tokio::test]
    async fn delayed_handler_projection_cannot_overwrite_newer_exact_seed() {
        let _guard = handler_test_lock().lock().await;
        let mut context = HandlerTestContext::new("delayed-handler-projection").await;

        let result: Result<()> = async {
            let zone_id = context.create_zone("zone-a").await;
            context.seed_active_authority(&zone_id).await;
            let authority = context.handler.get_control_authority_snapshot().await?;
            let seed = context
                .handler
                .music_player_controller
                .get_zone_startup_playback_seed(zone_id.clone())
                .await?;
            let exact_input = ZoneExactPlaybackSeedPublication {
                expected_control_authority_revision: authority.control_authority_revision,
                control_authority_publication_revision: authority.publication_revision,
                expected_snapshot_version: seed.committed_sync.snapshot.snapshot_version,
                expected_music_list_id: seed.player_state.music_list_id,
                order_projection_revision: None,
                active_working_order: None,
                active_queue_playback_state: None,
            };
            while context.emit_receiver.try_recv().is_ok() {}

            let projection_guard = install_handler_projection_test_gate();
            let projection_gate = projection_guard.gate();
            let delayed_handler = context.handler.cycle_playback_loop_mode(CyclePlaybackLoopModeInvoke {
                guard: crate::test_harness::current_playback_guard(&context.handler.db),
            });
            let publish_newer = async {
                timeout(Duration::from_secs(2), projection_gate.entered.notified())
                    .await
                    .expect("delayed Handler seam was not entered");
                context
                    .handler
                    .music_player_controller
                    .set_playback_loop_mode(zone_id.clone(), PlaybackLoopMode::OneShotQueue)
                    .await?;
                context
                    .handler
                    .music_player_controller
                    .publish_exact_playback_seed(zone_id.clone(), exact_input)
                    .await?;
                projection_gate.release.notify_one();
                Result::<()>::Ok(())
            };
            let (handler_result, exact_result) = timeout(Duration::from_secs(5), async {
                tokio::join!(delayed_handler, publish_newer)
            })
            .await
            .expect("delayed Handler/exact publication join timed out");
            handler_result?;
            exact_result?;
            drop(projection_guard);

            let mut states = Vec::new();
            while let Ok(emit) = context.emit_receiver.try_recv() {
                if let Emt::PlayerStateChanged(state) = emit {
                    states.push(state);
                }
            }
            let exact_index = states
                .iter()
                .position(|state| state.control_authority_publication_revision.is_some())
                .expect("newer exact state");
            assert_eq!(states[exact_index].loop_mode, Some(PlaybackLoopMode::OneShotQueue));
            assert!(
                states.iter().skip(exact_index + 1).all(|state| {
                    state.control_authority_publication_revision.is_some()
                        || state.loop_mode != Some(PlaybackLoopMode::RepeatOne)
                }),
                "a delayed Handler projection must not overwrite the newer exact seed"
            );
            Ok(())
        }
        .await;

        context.cleanup().await;
        result.unwrap();
    }

    #[tokio::test]
    async fn zone_popup_set_volume_publication_is_zone_mailbox_ordered() {
        let _guard = handler_test_lock().lock().await;
        let mut context = HandlerTestContext::new("zone-popup-volume-emit").await;

        let result: Result<()> = async {
            let zone_id = context.create_zone("zone-a").await;
            context.seed_active_authority(&zone_id).await;
            context.make_zone_controllable_for_handler_fixture(&zone_id).await;
            let expected_revision = context
                .handler
                .get_control_authority_snapshot()
                .await?
                .control_authority_revision;
            let authority = context.handler.get_control_authority_snapshot().await?;
            let seed = context
                .handler
                .music_player_controller
                .get_zone_startup_playback_seed(zone_id.clone())
                .await?;
            let exact_input = crate::music_player::types::ZoneExactPlaybackSeedPublication {
                expected_control_authority_revision: authority.control_authority_revision,
                control_authority_publication_revision: authority.publication_revision,
                expected_snapshot_version: seed.committed_sync.snapshot.snapshot_version,
                expected_music_list_id: seed.player_state.music_list_id,
                order_projection_revision: None,
                active_working_order: None,
                active_queue_playback_state: None,
            };
            // Only compare the two publications triggered below. Startup has
            // already published its own exact state while seeding authority.
            while context.emit_receiver.try_recv().is_ok() {}
            let gate_guard = MusicPlayerController::install_volume_publication_test_gate();
            let gate = gate_guard.gate();
            let zone = ActorRef::<ZoneMessage>::where_is(format!("zone_{zone_id}"))
                .expect("zone actor available for deterministic mailbox ordering");
            let set_volume = context.handler.zone_popup_set_volume(ZonePopupSetVolumeInvoke {
                zone_id: zone_id.clone(),
                volume: 0.42,
            });
            let queue_exact = async move {
                gate.wait_until_entered().await;
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                zone.cast(ZoneMessage::PublishExactPlaybackSeed {
                    input: exact_input,
                    reply: ractor::RpcReplyPort::from(reply_tx),
                })?;
                gate.release();
                reply_rx.await??;
                Result::<()>::Ok(())
            };
            let (volume_result, exact_result) = tokio::join!(set_volume, queue_exact);
            volume_result?;
            exact_result?;
            drop(gate_guard);

            let first = context.recv_player_state_changed().await?;
            let mut player_states = vec![first];
            while let Ok(message) = context.emit_receiver.try_recv() {
                if let Emt::PlayerStateChanged(state) = message {
                    player_states.push(state);
                }
            }
            let realtime_state = player_states
                .iter()
                .filter(|state| state.control_authority_publication_revision.is_none())
                .last()
                .expect("volume path publishes an unbound realtime state");
            anyhow::ensure!(
                player_states
                    .iter()
                    .any(|state| state.control_authority_publication_revision.is_some()),
                "deterministic hook must insert an exact publication"
            );
            anyhow::ensure!(realtime_state.zone_id == zone_id, "expected volume emit for popup zone");
            anyhow::ensure!(
                realtime_state.volume == Some(0.42),
                "Zone owner must publish the current non-default volume"
            );
            anyhow::ensure!(
                realtime_state.playback_state.is_some(),
                "owner publication must be a complete snapshot"
            );
            anyhow::ensure!(
                realtime_state.control_authority_revision == Some(expected_revision),
                "popup volume emit must carry the current control authority revision"
            );
            let realtime_index = player_states
                .iter()
                .position(|state| state.control_authority_publication_revision.is_none())
                .expect("realtime player state");
            let exact_index = player_states
                .iter()
                .position(|state| state.control_authority_publication_revision.is_some())
                .expect("queued exact player state");
            anyhow::ensure!(
                realtime_index < exact_index,
                "Zone mailbox must publish volume before queued exact seed"
            );
            Ok(())
        }
        .await;

        context.cleanup().await;
        result.unwrap();
    }

    #[tokio::test]
    async fn zone_popup_set_volume_missing_sender_does_not_rollback_mutation() {
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("zone-popup-volume-no-sender-db").await;
        let controller = MusicPlayerController::new().await.expect("controller without sender");
        let zone_id = controller
            .create_zone(Some("zone-volume-no-sender"), "Zone without sender", Vec::new())
            .await
            .expect("zone");

        controller
            .set_volume(zone_id.clone(), 0.42)
            .await
            .expect("mutation succeeds");
        assert!(
            (controller
                .get_volume(zone_id.clone())
                .await
                .expect("read committed volume")
                - 0.42)
                .abs()
                < f32::EPSILON,
            "missing player publication must not roll back volume"
        );

        let seed = controller
            .get_zone_startup_playback_seed(zone_id.clone())
            .await
            .expect("seed after committed mutation");
        let authority_revision = context
            .handler
            .get_control_authority_snapshot()
            .await
            .expect("authority")
            .control_authority_revision;
        let (emt_tx, mut recovered_rx) = unbounded_channel();
        let recovered_sender = Arc::new(EmitSender { emt_tx });
        let zone = ActorRef::<ZoneMessage>::where_is(format!("zone_{zone_id}"))
            .expect("zone actor remains available after mutation");
        zone.cast(ZoneMessage::TestSetEmitSender {
            emit_sender: recovered_sender,
        })
        .expect("restore publication sender");
        controller
            .publish_current_player_state(
                zone_id,
                ZoneCurrentPlayerStatePublication {
                    expected_control_authority_revision: authority_revision,
                    expected_snapshot_version: seed.committed_sync.snapshot.snapshot_version,
                    expected_music_list_id: seed.player_state.music_list_id,
                },
            )
            .await
            .expect("recover current projection without replaying mutation");
        let recovered = timeout(Duration::from_secs(2), recovered_rx.recv())
            .await
            .expect("recovery publication timeout")
            .expect("recovery channel open");
        let Emt::PlayerStateChanged(recovered) = recovered else {
            panic!("recovery must publish PlayerStateChanged");
        };
        assert_eq!(recovered.volume, Some(0.42));
        assert!(
            recovered.playback_state.is_some(),
            "recovery publication must contain core playback state"
        );
        assert_eq!(recovered.control_authority_revision, Some(authority_revision));
        assert_eq!(recovered.control_authority_publication_revision, None);
        assert_eq!(recovered.zone_sync_snapshot_version, None);

        controller.shutdown().await.expect("shutdown");
        context.cleanup().await;
    }

    #[tokio::test]
    async fn zone_popup_set_volume_remains_non_authority_exclusive() {
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("zone-popup-volume").await;

        let result: Result<()> = async {
            let authority_zone_id = context.create_zone("zone-a").await;
            let target_zone_id = context.create_zone("zone-b").await;
            context.seed_active_authority(&authority_zone_id).await;
            context
                .make_zone_controllable_for_handler_fixture(&target_zone_id)
                .await;
            let authority_volume_before = context
                .handler
                .music_player_controller
                .get_volume(authority_zone_id.clone())
                .await?;

            context
                .handler
                .zone_popup_set_volume(ZonePopupSetVolumeInvoke {
                    zone_id: target_zone_id.clone(),
                    volume: 0.25,
                })
                .await?;

            anyhow::ensure!(
                (context
                    .handler
                    .music_player_controller
                    .get_volume(target_zone_id.clone())
                    .await?
                    - 0.25)
                    .abs()
                    < f32::EPSILON,
                "target zone volume was not updated"
            );
            anyhow::ensure!(
                (context
                    .handler
                    .music_player_controller
                    .get_volume(authority_zone_id.clone())
                    .await?
                    - authority_volume_before)
                    .abs()
                    < f32::EPSILON,
                "authority zone volume changed during target-zone update"
            );
            anyhow::ensure!(
                context.handler.music_player_controller.get_current_zone_id().await? == authority_zone_id,
                "zone popup volume unexpectedly changed current zone"
            );
            Ok(())
        }
        .await;

        context.cleanup().await;
        result.unwrap();
    }

    #[tokio::test]
    async fn generic_next_previous_reject_captured_target_mismatch() {
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("generic-track-authority-routing").await;

        let result: Result<()> = async {
            let authority_zone_id = context.create_zone("zone-a").await;
            let requested_zone_id = context.create_zone("zone-b").await;
            context.seed_active_authority(&authority_zone_id).await;
            context.stop_zone_actor(&requested_zone_id).await;

            let previous = context
                .handler
                .prev_music(PrevMusicInvoke {
                    guard: crate::handler::playback::playback_test_guard(requested_zone_id.clone()),
                })
                .await;
            let next = context
                .handler
                .next_music(NextMusicInvoke {
                    guard: crate::handler::playback::playback_test_guard(requested_zone_id),
                })
                .await;

            anyhow::ensure!(
                context.handler.music_player_controller.get_current_zone_id().await? == authority_zone_id,
                "generic track controls must retain authority routing"
            );
            for result in [previous, next] {
                assert!(result.is_err(), "an old target must never redirect to the current Zone");
            }
            Ok(())
        }
        .await;

        context.cleanup().await;
        result.unwrap();
    }

    #[tokio::test]
    async fn zone_popup_next_previous_target_requested_non_authority_zone() {
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("zone-popup-track-target-routing").await;

        let result: Result<()> = async {
            let authority_zone_id = context.create_zone("zone-a").await;
            let target_zone_id = context.create_zone("zone-b").await;
            context.seed_active_authority(&authority_zone_id).await;
            context
                .make_zone_controllable_for_handler_fixture(&target_zone_id)
                .await;
            context.stop_zone_actor(&authority_zone_id).await;

            context
                .handler
                .zone_popup_prev_music(ZonePopupPrevMusicInvoke {
                    zone_id: target_zone_id.clone(),
                })
                .await?;
            context
                .handler
                .zone_popup_next_music(ZonePopupNextMusicInvoke {
                    zone_id: target_zone_id,
                })
                .await?;
            Ok(())
        }
        .await;

        context.cleanup().await;
        result.unwrap();
    }

    #[tokio::test]
    async fn zone_popup_next_previous_reject_uncontrollable_target_without_authority_fallback() {
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("zone-popup-track-uncontrollable").await;

        let result: Result<()> = async {
            let authority_zone_id = context.create_zone("zone-a").await;
            let target_zone_id = context.create_zone("zone-b").await;
            context.seed_active_authority(&authority_zone_id).await;
            let authority_before = context
                .handler
                .music_player_controller
                .get_playback_state(authority_zone_id.clone())
                .await?;
            let target_before = context
                .handler
                .music_player_controller
                .get_playback_state(target_zone_id.clone())
                .await?;

            for result in [
                context
                    .handler
                    .zone_popup_prev_music(ZonePopupPrevMusicInvoke {
                        zone_id: target_zone_id.clone(),
                    })
                    .await,
                context
                    .handler
                    .zone_popup_next_music(ZonePopupNextMusicInvoke {
                        zone_id: target_zone_id.clone(),
                    })
                    .await,
            ] {
                let error = result.expect_err("uncontrollable card zone must reject direct track replacement");
                let error_text = error.to_string();
                anyhow::ensure!(
                    error_text.contains(&target_zone_id)
                        && (error_text.contains("not currently available")
                            || error_text.contains("not currently controllable")),
                    "popup track replacement redirected away from the card zone: {error}"
                );
            }
            anyhow::ensure!(
                context.handler.music_player_controller.get_current_zone_id().await? == authority_zone_id,
                "rejected popup track replacement must not change authority"
            );
            anyhow::ensure!(
                context
                    .handler
                    .music_player_controller
                    .get_playback_state(authority_zone_id)
                    .await?
                    == authority_before,
                "rejected popup track replacement mutated authority playback"
            );
            anyhow::ensure!(
                context
                    .handler
                    .music_player_controller
                    .get_playback_state(target_zone_id)
                    .await?
                    == target_before,
                "rejected popup track replacement mutated target playback"
            );
            Ok(())
        }
        .await;

        context.cleanup().await;
        result.unwrap();
    }

    #[tokio::test]
    async fn zone_popup_next_previous_reject_snapshot_mismatch_without_mutation() {
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("zone-popup-track-stale-summary").await;

        let result: Result<()> = async {
            let authority_zone_id = context.create_zone("zone-a").await;
            let target_zone_id = context.create_zone("zone-b").await;
            context.seed_active_authority(&authority_zone_id).await;
            context
                .make_zone_controllable_for_handler_fixture(&target_zone_id)
                .await;
            let authority_before = context
                .handler
                .music_player_controller
                .get_playback_state(authority_zone_id.clone())
                .await?;
            let playback_before = context
                .handler
                .music_player_controller
                .get_playback_state(target_zone_id.clone())
                .await?;
            let mut bundle = context
                .handler
                .db
                .get_committed_authority_bundle()?
                .expect("authority bundle");
            let summary = bundle
                .snapshot
                .summaries
                .iter_mut()
                .find(|summary| summary.zone_id == target_zone_id)
                .expect("target summary");
            summary.snapshot_version = summary.snapshot_version.map(|version| version.saturating_add(1));
            context.handler.db.save_committed_authority_bundle(&bundle)?;

            for result in [
                context
                    .handler
                    .zone_popup_prev_music(ZonePopupPrevMusicInvoke {
                        zone_id: target_zone_id.clone(),
                    })
                    .await,
                context
                    .handler
                    .zone_popup_next_music(ZonePopupNextMusicInvoke {
                        zone_id: target_zone_id.clone(),
                    })
                    .await,
            ] {
                let error = result.expect_err("stale target summary must reject popup track replacement");
                anyhow::ensure!(
                    error.to_string().contains("stale"),
                    "unexpected stale rejection: {error}"
                );
            }
            anyhow::ensure!(
                context
                    .handler
                    .music_player_controller
                    .get_playback_state(target_zone_id)
                    .await?
                    == playback_before,
                "stale popup request mutated target playback state"
            );
            anyhow::ensure!(
                context.handler.music_player_controller.get_current_zone_id().await? == authority_zone_id,
                "stale popup request fell back to authority"
            );
            anyhow::ensure!(
                context
                    .handler
                    .music_player_controller
                    .get_playback_state(authority_zone_id)
                    .await?
                    == authority_before,
                "stale popup request mutated authority playback"
            );
            Ok(())
        }
        .await;

        context.cleanup().await;
        result.unwrap();
    }

    #[tokio::test]
    async fn zone_popup_track_replacement_rejects_marker_lag_without_mutation() {
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("popup-marker-lag").await;
        let authority_zone = context.create_zone("authority").await;
        let target_zone = context.create_zone("target").await;
        context.seed_active_authority(&authority_zone).await;
        context.make_zone_controllable_for_handler_fixture(&target_zone).await;

        let bundle = context.handler.db.get_committed_authority_bundle().unwrap().unwrap();
        let mut committed = context
            .handler
            .db
            .get_committed_zone_sync_snapshot(target_zone.clone())
            .unwrap()
            .unwrap();
        let live = context
            .handler
            .music_player_controller
            .get_zone_sync_snapshot(target_zone.clone())
            .await
            .unwrap();
        assert_eq!(live.snapshot.snapshot_version, committed.snapshot.snapshot_version);
        // The sync write reached storage, but the authority marker still describes
        // the old generation, which also matches the live actor. Reading live here
        // would incorrectly admit both commands.
        committed.snapshot.snapshot_version += 1;
        context
            .handler
            .db
            .save_committed_zone_sync_snapshot(&committed)
            .unwrap();
        let target_before = context
            .handler
            .music_player_controller
            .get_playback_state(target_zone.clone())
            .await
            .unwrap();
        let authority_before = context
            .handler
            .music_player_controller
            .get_playback_state(authority_zone.clone())
            .await
            .unwrap();

        for result in [
            context
                .handler
                .zone_popup_prev_music(ZonePopupPrevMusicInvoke {
                    zone_id: target_zone.clone(),
                })
                .await,
            context
                .handler
                .zone_popup_next_music(ZonePopupNextMusicInvoke {
                    zone_id: target_zone.clone(),
                })
                .await,
        ] {
            assert!(
                result
                    .expect_err("committed marker lag must reject")
                    .to_string()
                    .contains("stale")
            );
        }
        assert_eq!(
            context.handler.db.get_committed_authority_bundle().unwrap().unwrap(),
            bundle
        );
        assert_eq!(
            context
                .handler
                .db
                .get_committed_zone_sync_snapshot(target_zone.clone())
                .unwrap()
                .unwrap(),
            committed
        );
        assert_eq!(
            context
                .handler
                .music_player_controller
                .get_zone_sync_snapshot(target_zone.clone())
                .await
                .unwrap(),
            live
        );
        assert_eq!(
            context
                .handler
                .music_player_controller
                .get_playback_state(target_zone)
                .await
                .unwrap(),
            target_before
        );
        assert_eq!(
            context
                .handler
                .music_player_controller
                .get_playback_state(authority_zone.clone())
                .await
                .unwrap(),
            authority_before
        );
        assert_eq!(
            context
                .handler
                .music_player_controller
                .get_current_zone_id()
                .await
                .unwrap(),
            authority_zone
        );
        context.cleanup().await;
    }

    #[cfg(not(feature = "local-preview"))]
    include!("private_tests/playback.rs");

    #[tokio::test]
    async fn zone_popup_direct_control_fail_closes_instead_of_falling_back_to_authority_zone() {
        let _guard = handler_test_lock().lock().await;
        let context = HandlerTestContext::new("zone-popup-fail-closed").await;

        let result: Result<()> = async {
            let authority_zone_id = context.create_zone("zone-a").await;
            let target_zone_id = context.create_zone("zone-b").await;
            context.seed_active_authority(&authority_zone_id).await;

            // Both controls must reject the unavailable target instead of
            // falling back to the active authority's Zone.
            for seek in [true, false] {
                let result = if seek {
                    context
                        .handler
                        .control_zone_playback(lianyin_share::structs::invoke::ControlZonePlaybackInvoke {
                            target: crate::test_harness::zone_target(target_zone_id.clone()),
                            remote: None,
                            command: lianyin_share::structs::zone_control::ZoneCommand::Seek {
                                entry: lianyin_share::structs::zone_control::ZoneEntryIntent::Queue {
                                    queue_id: "queue".into(),
                                    cursor: lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                                        entry_id: uuid::Uuid::from_u128(1).into(),
                                    },
                                    input_id: 1,
                                },
                                position_ms: 999,
                            },
                        })
                        .await
                } else {
                    context
                        .handler
                        .zone_popup_play_pause(ZonePopupPlayPauseInvoke {
                            zone_id: target_zone_id.clone(),
                        })
                        .await
                };
                let error = result.expect_err("unavailable target rejects direct control");
                anyhow::ensure!(
                    error.to_string().contains("not currently controllable"),
                    "expected direct-control rejection, got: {error}"
                );
            }
            anyhow::ensure!(
                context
                    .handler
                    .music_player_controller
                    .get_position(target_zone_id.clone())
                    .await?
                    .current_ms
                    == 0,
                "target zone position changed despite fail-closed gate"
            );
            anyhow::ensure!(
                context
                    .handler
                    .music_player_controller
                    .get_position(authority_zone_id.clone())
                    .await?
                    .current_ms
                    == 0,
                "authority zone position changed after target-zone fail-closed"
            );
            anyhow::ensure!(
                context.handler.music_player_controller.get_current_zone_id().await? == authority_zone_id,
                "fail-closed direct control unexpectedly changed current zone"
            );
            Ok(())
        }
        .await;

        context.cleanup().await;
        result.unwrap();
    }
}

#[cfg(test)]
pub(crate) fn playback_test_guard(zone_id: ZoneId) -> PlaybackAuthorityGuard {
    let snapshot = crate::db::AppDb::get()
        .get_committed_authority_bundle()
        .unwrap()
        .unwrap()
        .snapshot;
    PlaybackAuthorityGuard {
        target: lianyin_share::structs::zone_control::ZoneTarget {
            zone_id,
            host_endpoint_id: snapshot.local_endpoint_id.unwrap(),
        },
        control_authority_revision: snapshot.control_authority_revision,
        authority_phase: if matches!(snapshot.authority, ZoneControlAuthorityState::Active { .. }) {
            AuthorityLifecyclePhase::Active
        } else {
            AuthorityLifecyclePhase::Frozen
        },
        remote: None,
    }
}
