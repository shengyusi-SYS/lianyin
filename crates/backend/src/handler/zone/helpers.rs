use super::*;
use crate::music_player::types::{
    AudioDeviceInfo, PlaybackProjectionChanged, ZoneCurrentPlayerStatePublication, ZoneExactPlaybackSeedPublication,
};
use cpal::SampleFormat;
use lianyin_share::structs::emit::{Emt, PlaybackBaselineProof, PlaybackBaselineRefreshedMsg};
use lianyin_share::structs::invoke::RefreshCurrentPlaybackBaselineInvoke;
use lianyin_share::structs::player_state::{AudioQuality, ZoneControlAuthorityState};

#[cfg(test)]
type SubscribeControlBarMidflightHook = Box<dyn FnOnce(&Handler) -> Result<()> + Send + 'static>;

#[cfg(test)]
fn subscribe_control_bar_midflight_hook_slot() -> &'static std::sync::Mutex<Option<SubscribeControlBarMidflightHook>> {
    static SLOT: std::sync::OnceLock<std::sync::Mutex<Option<SubscribeControlBarMidflightHook>>> =
        std::sync::OnceLock::new();
    SLOT.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(test)]
pub(super) fn install_subscribe_control_bar_midflight_hook(hook: SubscribeControlBarMidflightHook) {
    *subscribe_control_bar_midflight_hook_slot()
        .lock()
        .expect("subscribe control bar hook lock poisoned") = Some(hook);
}

#[cfg(test)]
fn run_subscribe_control_bar_midflight_hook(handler: &Handler) -> Result<()> {
    if let Some(hook) = subscribe_control_bar_midflight_hook_slot()
        .lock()
        .expect("subscribe control bar hook lock poisoned")
        .take()
    {
        hook(handler)?;
    }
    Ok(())
}

#[cfg(not(test))]
fn run_subscribe_control_bar_midflight_hook(_handler: &Handler) -> Result<()> {
    Ok(())
}

impl Handler {
    pub(super) async fn publish_current_zone_player_state(&self, zone_id: &ZoneId) -> Result<()> {
        let seed = self
            .music_player_controller
            .get_zone_startup_playback_seed(zone_id.clone())
            .await?;
        self.music_player_controller
            .publish_current_player_state(
                zone_id.clone(),
                ZoneCurrentPlayerStatePublication {
                    expected_control_authority_revision: seed
                        .player_state
                        .control_authority_revision
                        .unwrap_or_default(),
                    expected_snapshot_version: seed.committed_sync.snapshot.snapshot_version,
                    expected_music_list_id: seed.player_state.music_list_id,
                },
            )
            .await
    }

    pub(super) async fn best_effort_publish_current_zone_player_state(
        &self,
        zone_id: &ZoneId,
        warning_context: &'static str,
    ) {
        let result = self.publish_current_zone_player_state(zone_id).await;
        if let Err(error) = result {
            let reason = match error.to_string().as_str() {
                "player_state_publication_generation_mismatch" => "player_state_publication_generation_mismatch",
                _ => "player_state_publication_rpc_failed",
            };
            warn!(
                zone_id = %zone_id,
                control_plane_committed = true,
                publication_failed = true,
                reason,
                error = %error,
                "{warning_context}"
            );
        }
    }

    /// 订阅控制栏数据更新
    pub async fn subscribe_control_bar(&self) -> Result<()> {
        debug!("subscribe_control_bar: sending initial data");

        let authority_snapshot =
            resolve_subscribe_control_bar_authority_snapshot(self.get_control_authority_snapshot().await)?;
        let authority_zone_id = authority_snapshot.snapshot.local_zone_id().map(String::as_str);
        info!(
            event = "control_bar_bootstrap_authority",
            publication_revision = authority_snapshot.publication_revision,
            control_authority_revision = authority_snapshot.control_authority_revision,
            authority_active = matches!(authority_snapshot.authority, ZoneControlAuthorityState::Active { .. }),
            authority_has_zone = authority_zone_id.is_some(),
            summary_count = authority_snapshot.summaries.len(),
            "control bar bootstrap authority resolved"
        );
        self.emit_sender
            .control_authority_changed(authority_snapshot.clone())
            .await;

        let mut zones = self.music_player_controller.get_all_zones().await?;
        zones.sort_by_key(|z| z.sort_order);
        info!(
            event = "control_bar_bootstrap_zone_roster",
            zone_count = zones.len(),
            authority_zone_in_roster = authority_zone_id
                .is_some_and(|authority_zone_id| zones.iter().any(|zone| zone.id == authority_zone_id)),
            "control bar bootstrap zone roster resolved"
        );
        self.emit_sender.zone_list_changed(zones).await;

        self.publish_current_playback_baseline(None).await?;

        info!(
            event = "control_bar_bootstrap_complete",
            "control bar bootstrap data sent"
        );
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    pub async fn refresh_current_playback_baseline(&self, params: RefreshCurrentPlaybackBaselineInvoke) -> Result<()> {
        self.publish_current_playback_baseline(Some(params.request_id)).await
    }

    async fn publish_current_playback_baseline(&self, request_id: Option<uuid::Uuid>) -> Result<()> {
        for attempt in 0..2 {
            let authority_snapshot =
                resolve_subscribe_control_bar_authority_snapshot(self.get_control_authority_snapshot().await)?;
            self.emit_sender
                .control_authority_changed(authority_snapshot.clone())
                .await;
            let result = match &authority_snapshot.authority {
                ZoneControlAuthorityState::Active { target }
                    if authority_snapshot.snapshot.active_local_zone_id().is_none() =>
                {
                    if request_id.is_none() {
                        // Initial subscription leaves remote delivery with its
                        // original observer; no recovery request is invented.
                        return Ok(());
                    }
                    self.music_player_controller
                        .refresh_selected_shared_baseline(target.clone(), authority_snapshot.control_authority_revision)
                        .await
                }
                _ => {
                    self.emit_subscribe_control_bar_current_zone_bridge_seed(&authority_snapshot)
                        .await
                }
            };
            match result {
                Ok(proof) => {
                    if let Some(request_id) = request_id {
                        self.emit_sender
                            .try_emit(Emt::PlaybackBaselineRefreshed(PlaybackBaselineRefreshedMsg {
                                request_id,
                                target: authority_snapshot.authority.target().cloned(),
                                proof,
                            }))
                            .map_err(|_| anyhow::anyhow!("playback_baseline_completion_delivery_failed"))?;
                    }
                    return Ok(());
                }
                Err(error) if attempt == 0 && error.is::<PlaybackProjectionChanged>() => {}
                Err(error) => return Err(error),
            }
        }
        unreachable!("bounded baseline retry must return")
    }

    pub(super) async fn emit_subscribe_control_bar_current_zone_bridge_seed(
        &self,
        authority_a: &GetControlAuthoritySnapshotReturn,
    ) -> Result<PlaybackBaselineProof> {
        let Some(zone_id) = authority_a.snapshot.active_local_zone_id() else {
            debug!(
                reason = "authority_not_active",
                "subscribe_control_bar: startup seed unavailable"
            );
            if authority_a != &self.get_control_authority_snapshot().await? {
                anyhow::bail!(PlaybackProjectionChanged::Seed);
            }
            if matches!(authority_a.authority, ZoneControlAuthorityState::Active { .. }) {
                anyhow::bail!(lianyin_share::structs::zone_control::ZoneAccessError::HostUnavailable);
            }
            return Ok(PlaybackBaselineProof::AuthorityOnly {
                publication_revision: authority_a.publication_revision,
                control_authority_revision: authority_a.control_authority_revision,
                phase: Self::authority_lifecycle_phase(&authority_a.snapshot),
            });
        };
        let seed = match self
            .music_player_controller
            .get_zone_startup_playback_seed(zone_id.clone())
            .await
        {
            Ok(seed) => seed,
            Err(_) => {
                warn!(
                    reason = "subscribe_control_bar_seed_atomic_seed_unavailable",
                    "subscribe_control_bar: startup seed rejected"
                );
                anyhow::bail!("subscribe_control_bar_seed_atomic_seed_unavailable");
            }
        };
        let player_state = seed.player_state;
        let seed_has_music = player_state.music_id.is_some();
        let seed_has_title = player_state.title.as_deref().is_some_and(|title| !title.is_empty());
        let seed_has_cover = player_state
            .cover_hash
            .as_deref()
            .is_some_and(|cover_hash| !cover_hash.is_empty());
        let seed_snapshot_version = seed.committed_sync.snapshot.snapshot_version;
        let (mut publication_permit, active_working_order, active_queue_playback_state) =
            if let Some(queue_id) = player_state.music_list_id.as_deref() {
                let permit = self
                    .queue_working_order_runtime
                    .acquire_publication_permit(queue_id)
                    .await;
                let (_, working_order, queue_playback_state) = self
                    .read_queue_order_projection(zone_id, queue_id)
                    .await
                    .map_err(|error| {
                        if error.is::<PlaybackProjectionChanged>() {
                            error
                        } else {
                            error.context("subscribe_control_bar_seed_order_view_read_failed")
                        }
                    })?;
                (Some(permit), working_order, queue_playback_state)
            } else {
                (None, None, None)
            };

        if run_subscribe_control_bar_midflight_hook(self).is_err() {
            warn!(
                reason = "subscribe_control_bar_seed_test_hook_failed",
                "subscribe_control_bar: startup seed rejected"
            );
            anyhow::bail!("subscribe_control_bar_seed_test_hook_failed");
        }
        let authority_b = match self.get_control_authority_snapshot().await {
            Ok(authority) => authority,
            Err(_) => {
                warn!(
                    reason = "subscribe_control_bar_seed_authority_recheck_failed",
                    "subscribe_control_bar: startup seed rejected"
                );
                anyhow::bail!("subscribe_control_bar_seed_authority_recheck_failed");
            }
        };
        let summary_snapshot_version = authority_a
            .summaries
            .iter()
            .find(|summary| summary.zone_id == *zone_id)
            .and_then(|summary| summary.snapshot_version);
        let seed_zone_matches = player_state.zone_id == *zone_id && seed.committed_sync.snapshot.zone_id == *zone_id;
        let generation_matches = authority_a == &authority_b
            && seed_zone_matches
            && summary_snapshot_version == Some(seed.committed_sync.snapshot.snapshot_version)
            && player_state.control_authority_revision == Some(authority_a.control_authority_revision);
        if !generation_matches {
            warn!(
                reason = "subscribe_control_bar_seed_generation_mismatch",
                "subscribe_control_bar: startup seed rejected"
            );
            anyhow::bail!(PlaybackProjectionChanged::Seed);
        }

        let input = ZoneExactPlaybackSeedPublication {
            expected_control_authority_revision: authority_a.control_authority_revision,
            control_authority_publication_revision: authority_a.publication_revision,
            expected_snapshot_version: seed.committed_sync.snapshot.snapshot_version,
            expected_music_list_id: player_state.music_list_id,
            order_projection_revision: publication_permit.as_mut().map(|permit| permit.next_revision()),
            active_working_order,
            active_queue_playback_state,
        };
        self.music_player_controller
            .publish_exact_playback_seed(zone_id.clone(), input)
            .await?;
        info!(
            event = "control_bar_bootstrap_exact_seed",
            snapshot_version = seed_snapshot_version,
            has_music = seed_has_music,
            has_title = seed_has_title,
            has_cover = seed_has_cover,
            "control bar exact startup seed published"
        );
        Ok(PlaybackBaselineProof::LocalExact {
            publication_revision: authority_a.publication_revision,
            control_authority_revision: authority_a.control_authority_revision,
            snapshot_version: seed_snapshot_version,
        })
    }
}

pub(super) fn resolve_subscribe_control_bar_authority_snapshot(
    authority_snapshot: Result<GetControlAuthoritySnapshotReturn>,
) -> Result<GetControlAuthoritySnapshotReturn> {
    authority_snapshot
        .map_err(|error| anyhow::anyhow!("subscribe_control_bar: failed to load authority snapshot: {error}"))
}

#[cfg(test)]
pub(super) fn resolve_subscribe_control_bar_current_zone_bridge_seed(
    current_zone_snapshot: Result<LiveZoneInfoResult>,
) -> Option<ZoneInfo> {
    match current_zone_snapshot {
        Ok(snapshot) => startup_current_zone_bridge_seed(snapshot),
        Err(error) => {
            warn!(
                error = %error,
                "subscribe_control_bar: current-zone bridge seed unavailable"
            );
            None
        }
    }
}

#[cfg(test)]
pub(super) fn startup_current_zone_bridge_seed(snapshot: LiveZoneInfoResult) -> Option<ZoneInfo> {
    snapshot.runtime_fresh.then_some(snapshot.info)
}

/// 常见采样率集合（用于展开范围型采样率）
pub(super) const COMMON_SAMPLE_RATES: &[u32] = &[44100, 48000, 88200, 96000, 176400, 192000];

/// 从 cpal SampleFormat 提取位深
pub(super) fn sample_format_bit_depth(format: SampleFormat) -> u16 {
    match format {
        SampleFormat::I8 | SampleFormat::U8 => 8,
        SampleFormat::I16 | SampleFormat::U16 => 16,
        SampleFormat::I24 | SampleFormat::U24 => 24,
        SampleFormat::I32 | SampleFormat::U32 | SampleFormat::F32 => 32,
        SampleFormat::I64 | SampleFormat::U64 | SampleFormat::F64 => 64,
        _ => 16,
    }
}

/// 从 AudioDeviceInfo 提取统一的音质选项列表
pub(super) fn extract_supported_qualities(info: &AudioDeviceInfo) -> Vec<AudioQuality> {
    let Some(ref configs) = info.supported_output_configs else {
        return Vec::new();
    };

    let mut qualities = Vec::new();

    for config in configs {
        let min = config.min_sample_rate();
        let max = config.max_sample_rate();
        let channels = config.channels();
        let bit_depth = sample_format_bit_depth(config.sample_format());

        if min == max {
            qualities.push(AudioQuality {
                sample_rate: min,
                channels,
                bit_depth,
            });
        } else {
            for &rate in COMMON_SAMPLE_RATES {
                if rate >= min && rate <= max {
                    qualities.push(AudioQuality {
                        sample_rate: rate,
                        channels,
                        bit_depth,
                    });
                }
            }
        }
    }

    qualities.sort_by(|a, b| {
        b.sample_rate
            .cmp(&a.sample_rate)
            .then(b.bit_depth.cmp(&a.bit_depth))
            .then(b.channels.cmp(&a.channels))
    });
    qualities.dedup();
    qualities
}
