use crate::playback_state::PlaybackFacts;
use lianyin_share::structs::invoke::SystemMediaTransportRejectReason;
use std::fmt;

/// Platform action availability derived from the accepted application projection.
/// Platforms receive these values, never Zone membership or permission rules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SystemMediaCapabilities {
    pub(crate) play: bool,
    pub(crate) pause: bool,
    pub(crate) stop: bool,
    pub(crate) next: bool,
    pub(crate) previous: bool,
    pub(crate) seek: bool,
}

impl SystemMediaCapabilities {
    pub(crate) fn from_facts(cache: &PlaybackFacts) -> Self {
        use lianyin_share::structs::{permission::Permissions, player_state::AuthorityLifecyclePhase};
        let Some(guard) = cache.current_playback_guard() else {
            return Self::default();
        };
        let available = guard.remote.is_some()
            || cache
                .zone_authority_summary(&guard.target.zone_id)
                .is_some_and(|summary| summary.is_available);
        let transport = available && cache.current_action_allowed(Permissions::ZONE_TRANSPORT);
        let frozen = guard.authority_phase == AuthorityLifecyclePhase::Frozen;
        Self {
            play: transport,
            pause: transport && !frozen,
            stop: guard.remote.is_none() || transport,
            next: transport,
            previous: transport && !frozen,
            seek: available
                && cache.current_action_allowed(Permissions::ZONE_SEEK)
                && cache.state_for_target(&guard.target).is_none_or(|state| {
                    !crate::playback_display::retains_system_media_track(state)
                        && state.playback_source.as_ref().is_none_or(|source| source.can_seek)
                })
                && cache.current_entry_intent().is_some(),
        }
    }

    /// Stable JNI action bits, shared with AndroidNotificationSnapshot.java.
    #[cfg(any(target_os = "android", test))]
    pub(crate) const fn command_bits(self) -> u32 {
        self.play as u32
            | ((self.pause as u32) << 1)
            | ((self.next as u32) << 2)
            | ((self.previous as u32) << 3)
            | ((self.seek as u32) << 4)
            | ((self.stop as u32) << 5)
    }
}

#[cfg(target_os = "windows")]
use crate::plugin::desktop_media::session::MvpDesktopMediaSessionKey;
use lianyin_share::structs::player_state::{PlaybackPosition, ZoneId};
#[cfg(target_os = "windows")]
use lianyin_share::structs::{
    invoke::{PlaybackAuthorityGuard, SystemMediaTransportCommand},
    player_state::AuthorityLifecyclePhase,
};
#[cfg(target_os = "windows")]
use std::sync::{Arc, RwLock};
#[cfg(target_os = "windows")]
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PositionContext {
    pub current_ms: u64,
    pub can_seek: bool,
    pub total_ms: Option<u64>,
}

impl From<&PlaybackPosition> for PositionContext {
    fn from(value: &PlaybackPosition) -> Self {
        Self {
            current_ms: value.current_ms,
            can_seek: true,
            total_ms: (value.total_ms > 0).then_some(value.total_ms),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemMediaCommand {
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    SeekTo { position_ms: u64 },
    SeekBy { delta_ms: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    MissingPosition,
    MissingAuthority,
    StaleRevision,
    PhaseBlocked,
    ZoneMismatch,
    Unavailable,
    Uncontrollable,
}

impl DropReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingPosition => "missing_position",
            Self::MissingAuthority => "missing_authority",
            Self::StaleRevision => "stale_revision",
            Self::PhaseBlocked => "phase_blocked",
            Self::ZoneMismatch => "zone_mismatch",
            Self::Unavailable => "unavailable",
            Self::Uncontrollable => "uncontrollable",
        }
    }
}

impl fmt::Display for DropReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str((*self).as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedSystemMediaAction {
    Play { zone_id: ZoneId },
    Pause { zone_id: ZoneId },
    Toggle { zone_id: ZoneId },
    Stop { zone_id: ZoneId },
    Next { zone_id: ZoneId },
    Previous { zone_id: ZoneId },
    Seek { zone_id: ZoneId, position_ms: u64 },
    Drop { reason: DropReason },
}

pub const fn mapped_action_for_command(command: &SystemMediaCommand) -> &'static str {
    match command {
        SystemMediaCommand::Play => "play_zone",
        SystemMediaCommand::Pause => "pause_zone",
        SystemMediaCommand::Toggle => "switch_play_pause_music",
        SystemMediaCommand::Stop => "stop_zone",
        SystemMediaCommand::Next => "next_music",
        SystemMediaCommand::Previous => "prev_music",
        SystemMediaCommand::SeekTo { .. } | SystemMediaCommand::SeekBy { .. } => "seek_music",
    }
}

pub fn resolve_command(
    zone_id: &str,
    command: SystemMediaCommand,
    position_ctx: Option<PositionContext>,
) -> ResolvedSystemMediaAction {
    if matches!(
        command,
        SystemMediaCommand::SeekTo { .. } | SystemMediaCommand::SeekBy { .. }
    ) && position_ctx.is_some_and(|ctx| !ctx.can_seek)
    {
        return ResolvedSystemMediaAction::Drop {
            reason: DropReason::Uncontrollable,
        };
    }
    let zone_id = zone_id.to_string();
    match command {
        SystemMediaCommand::Play => ResolvedSystemMediaAction::Play { zone_id },
        SystemMediaCommand::Pause => ResolvedSystemMediaAction::Pause { zone_id },
        SystemMediaCommand::Toggle => ResolvedSystemMediaAction::Toggle { zone_id },
        SystemMediaCommand::Stop => ResolvedSystemMediaAction::Stop { zone_id },
        SystemMediaCommand::Next => ResolvedSystemMediaAction::Next { zone_id },
        SystemMediaCommand::Previous => ResolvedSystemMediaAction::Previous { zone_id },
        SystemMediaCommand::SeekTo { position_ms } => ResolvedSystemMediaAction::Seek {
            zone_id,
            position_ms: clamp_absolute_seek(position_ms, position_ctx),
        },
        SystemMediaCommand::SeekBy { delta_ms } => match resolve_relative_seek(position_ctx, delta_ms) {
            Some(position_ms) => ResolvedSystemMediaAction::Seek { zone_id, position_ms },
            None => ResolvedSystemMediaAction::Drop {
                reason: DropReason::MissingPosition,
            },
        },
    }
}

fn clamp_absolute_seek(position_ms: u64, position_ctx: Option<PositionContext>) -> u64 {
    match position_ctx.and_then(|ctx| ctx.total_ms) {
        Some(total_ms) => position_ms.min(total_ms),
        None => position_ms,
    }
}

fn resolve_relative_seek(position_ctx: Option<PositionContext>, delta_ms: i64) -> Option<u64> {
    let position_ctx = position_ctx?;
    let mut next_position = i128::from(position_ctx.current_ms) + i128::from(delta_ms);
    if next_position < 0 {
        next_position = 0;
    }
    if let Some(total_ms) = position_ctx.total_ms {
        next_position = next_position.min(i128::from(total_ms));
    }
    Some(next_position as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "windows")]
    use lianyin_share::structs::player_state::{
        PlaybackState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
    };
    #[cfg(target_os = "windows")]
    fn resolve_test_command(
        envelope: &MvpDesktopMediaCommandEnvelope,
        snapshot: &ZoneControlAuthoritySnapshot,
        _playback: Option<PlaybackState>,
        position: Option<PositionContext>,
    ) -> Result<(PlaybackAuthorityGuard, SystemMediaTransportCommand), DropReason> {
        let target = snapshot.authority.target().ok_or(DropReason::MissingAuthority)?.clone();
        let guard = PlaybackAuthorityGuard {
            target: target.clone(),
            remote: None,
            control_authority_revision: snapshot.control_authority_revision,
            authority_phase: match snapshot.authority {
                ZoneControlAuthorityState::Active { .. } => AuthorityLifecyclePhase::Active,
                _ => AuthorityLifecyclePhase::Frozen,
            },
        };
        let allowed = snapshot
            .summaries
            .iter()
            .any(|summary| summary.zone_id == target.zone_id && summary.is_available && summary.can_accept_controls);
        resolve_guarded_command(envelope, &guard, allowed, position)
    }

    #[test]
    fn audio_resource_unseekable_context_rejects_seek() {
        for command in [
            SystemMediaCommand::SeekTo { position_ms: 42 },
            SystemMediaCommand::SeekBy { delta_ms: 42 },
        ] {
            let context = PositionContext {
                current_ms: 0,
                total_ms: None,
                can_seek: false,
            };
            assert_eq!(
                resolve_command("zone-a", command.clone(), Some(context)),
                ResolvedSystemMediaAction::Drop {
                    reason: DropReason::Uncontrollable
                }
            );
            assert_eq!(
                resolve_command(
                    "zone-a",
                    command,
                    Some(PositionContext {
                        can_seek: true,
                        ..context
                    })
                ),
                ResolvedSystemMediaAction::Seek {
                    zone_id: "zone-a".into(),
                    position_ms: 42
                }
            );
        }
    }

    #[test]
    fn system_media_explicit_play_pause_stop_do_not_fall_back_to_toggle() {
        let zone_id = "zone-a".to_string();
        assert_eq!(
            resolve_command(&zone_id, SystemMediaCommand::Play, None),
            ResolvedSystemMediaAction::Play {
                zone_id: zone_id.clone(),
            }
        );
        assert_eq!(
            resolve_command(&zone_id, SystemMediaCommand::Pause, None),
            ResolvedSystemMediaAction::Pause {
                zone_id: zone_id.clone(),
            }
        );
        assert_eq!(
            resolve_command(&zone_id, SystemMediaCommand::Stop, None),
            ResolvedSystemMediaAction::Stop { zone_id }
        );
    }

    #[test]
    fn system_media_seek_by_without_position_drops_instead_of_guessing_zero() {
        let result = resolve_command("zone-a", SystemMediaCommand::SeekBy { delta_ms: 10_000 }, None);
        assert_eq!(
            result,
            ResolvedSystemMediaAction::Drop {
                reason: DropReason::MissingPosition,
            }
        );
    }

    #[test]
    fn system_media_seek_by_clamps_with_known_total() {
        let result = resolve_command(
            "zone-a",
            SystemMediaCommand::SeekBy { delta_ms: 10_000 },
            Some(PositionContext {
                can_seek: true,
                current_ms: 5_000,
                total_ms: Some(12_000),
            }),
        );
        assert_eq!(
            result,
            ResolvedSystemMediaAction::Seek {
                zone_id: "zone-a".to_string(),
                position_ms: 12_000,
            }
        );
    }

    #[test]
    fn system_media_seek_by_clamps_to_zero_without_total() {
        let result = resolve_command(
            "zone-a",
            SystemMediaCommand::SeekBy { delta_ms: -10_000 },
            Some(PositionContext {
                can_seek: true,
                current_ms: 3_000,
                total_ms: None,
            }),
        );
        assert_eq!(
            result,
            ResolvedSystemMediaAction::Seek {
                zone_id: "zone-a".to_string(),
                position_ms: 0,
            }
        );
    }

    #[test]
    fn system_media_seek_to_without_duration_keeps_absolute_position() {
        let result = resolve_command(
            "zone-a",
            SystemMediaCommand::SeekTo { position_ms: 42_000 },
            Some(PositionContext {
                can_seek: true,
                current_ms: 5_000,
                total_ms: None,
            }),
        );
        assert_eq!(
            result,
            ResolvedSystemMediaAction::Seek {
                zone_id: "zone-a".to_string(),
                position_ms: 42_000,
            }
        );
    }

    #[cfg(target_os = "windows")]
    // JUSTIFY(default/T0): pure envelope/observed-snapshot resolution without OS or IO access.
    #[test]
    fn system_media_command_envelope_rejects_stale_revision_and_resolves_relative_seek() {
        use crate::plugin::desktop_media::session::{MvpDesktopMediaAttemptKey, MvpDesktopMediaSessionKey};
        use lianyin_share::structs::player_state::{
            AuthorityLifecyclePhase, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
            ZoneSyncState, ZoneTransportPreference,
        };

        let session_key = MvpDesktopMediaSessionKey {
            attempt_key: MvpDesktopMediaAttemptKey {
                control_authority_revision: 7,
                local_generation: 2,
                target: crate::zone_test_support::target("zone-a".to_string()),
                remote: None,
                authority_phase: AuthorityLifecyclePhase::Active,
            },
            content_identity: crate::plugin::desktop_media::session::DesktopMediaContentIdentity::Music(
                uuid::Uuid::now_v7().into(),
            ),
            play_cursor: None,
            entry: None,
        };
        let envelope = MvpDesktopMediaCommandEnvelope {
            command_id: uuid::Uuid::now_v7(),
            session_key,
            command: SystemMediaCommand::SeekBy { delta_ms: 5_000 },
        };
        let mut snapshot = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 6,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            }],
        };
        assert_eq!(
            resolve_test_command(&envelope, &snapshot, Some(PlaybackState::Playing), None),
            Err(DropReason::StaleRevision)
        );
        snapshot.control_authority_revision = 7;
        assert_eq!(
            resolve_test_command(
                &envelope,
                &snapshot,
                Some(PlaybackState::Playing),
                Some(PositionContext {
                    can_seek: true,
                    current_ms: 10_000,
                    total_ms: Some(12_000)
                }),
            )
            .unwrap()
            .1,
            lianyin_share::structs::invoke::SystemMediaTransportCommand::SeekTo {
                position_ms: 12_000,
                entry: None
            }
        );
    }

    #[cfg(target_os = "windows")]
    // JUSTIFY(default/T0): pure Stop guard resolution; no OS media session or output is opened.
    #[test]
    fn system_media_command_envelope_active_stop_does_not_require_available_output() {
        use crate::plugin::desktop_media::session::{MvpDesktopMediaAttemptKey, MvpDesktopMediaSessionKey};

        let mut envelope = MvpDesktopMediaCommandEnvelope {
            command_id: uuid::Uuid::now_v7(),
            session_key: MvpDesktopMediaSessionKey {
                attempt_key: MvpDesktopMediaAttemptKey {
                    control_authority_revision: 7,
                    local_generation: 1,
                    target: crate::zone_test_support::target("zone-a".to_string()),
                    remote: None,
                    authority_phase: AuthorityLifecyclePhase::Active,
                },
                content_identity: crate::plugin::desktop_media::session::DesktopMediaContentIdentity::Music(
                    uuid::Uuid::now_v7().into(),
                ),
                play_cursor: None,
                entry: None,
            },
            command: SystemMediaCommand::Stop,
        };
        let mut snapshot = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 7,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        };
        assert_eq!(
            resolve_test_command(&envelope, &snapshot, Some(PlaybackState::Error), None)
                .unwrap()
                .1,
            SystemMediaTransportCommand::Stop
        );
        envelope.command = SystemMediaCommand::Play;
        assert_eq!(
            resolve_test_command(&envelope, &snapshot, Some(PlaybackState::Error), None),
            Err(DropReason::Unavailable)
        );
        envelope.command = SystemMediaCommand::Stop;
        snapshot.control_authority_revision += 1;
        assert_eq!(
            resolve_test_command(&envelope, &snapshot, Some(PlaybackState::Error), None),
            Err(DropReason::StaleRevision)
        );
    }

    #[cfg(target_os = "windows")]
    // JUSTIFY(default/T0): pure fail-closed priority and Frozen Toggle resolution.
    #[test]
    fn system_media_command_envelope_missing_target_precedes_stale_phase_and_toggle_none_blocks() {
        use crate::plugin::desktop_media::session::{MvpDesktopMediaAttemptKey, MvpDesktopMediaSessionKey};
        use lianyin_share::structs::player_state::{
            AuthorityLifecyclePhase, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
            ZoneSyncState, ZoneTransportPreference,
        };

        let envelope = MvpDesktopMediaCommandEnvelope {
            command_id: uuid::Uuid::now_v7(),
            session_key: MvpDesktopMediaSessionKey {
                attempt_key: MvpDesktopMediaAttemptKey {
                    control_authority_revision: 6,
                    local_generation: 1,
                    target: crate::zone_test_support::target("zone-a".to_string()),
                    remote: None,
                    authority_phase: AuthorityLifecyclePhase::Active,
                },
                content_identity: crate::plugin::desktop_media::session::DesktopMediaContentIdentity::Music(
                    uuid::Uuid::now_v7().into(),
                ),
                play_cursor: None,
                entry: None,
            },
            command: SystemMediaCommand::Play,
        };
        let missing = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 7,
            authority: ZoneControlAuthorityState::Frozen { last_target: None },
            summaries: Vec::new(),
        };
        assert_eq!(
            resolve_test_command(&envelope, &missing, None, None),
            Err(DropReason::MissingAuthority)
        );

        let mut toggle = envelope;
        toggle.session_key.attempt_key.control_authority_revision = 7;
        toggle.session_key.attempt_key.authority_phase = AuthorityLifecyclePhase::Frozen;
        toggle.command = SystemMediaCommand::Toggle;
        let frozen = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 7,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a".to_string())),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            }],
        };
        assert_eq!(
            resolve_test_command(&toggle, &frozen, None, None),
            Err(DropReason::PhaseBlocked)
        );
    }
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MvpDesktopMediaCommandEnvelope {
    pub command_id: Uuid,
    pub session_key: MvpDesktopMediaSessionKey,
    pub command: SystemMediaCommand,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Default)]
pub struct DesktopMediaAcceptedTokenStore {
    inner: Arc<RwLock<Option<MvpDesktopMediaSessionKey>>>,
}

#[cfg(target_os = "windows")]
impl DesktopMediaAcceptedTokenStore {
    pub fn current(&self) -> Option<MvpDesktopMediaSessionKey> {
        match self.inner.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub fn replace(&self, value: Option<MvpDesktopMediaSessionKey>) {
        match self.inner.write() {
            Ok(mut guard) => *guard = value,
            Err(poisoned) => *poisoned.into_inner() = value,
        }
    }

    pub fn capture(&self, command: SystemMediaCommand) -> Option<MvpDesktopMediaCommandEnvelope> {
        Some(MvpDesktopMediaCommandEnvelope {
            command_id: Uuid::now_v7(),
            session_key: self.current()?,
            command,
        })
    }
}

impl From<SystemMediaTransportRejectReason> for DropReason {
    fn from(value: SystemMediaTransportRejectReason) -> Self {
        match value {
            SystemMediaTransportRejectReason::StaleRevision => Self::StaleRevision,
            SystemMediaTransportRejectReason::PhaseBlocked => Self::PhaseBlocked,
            SystemMediaTransportRejectReason::ZoneMismatch => Self::ZoneMismatch,
            SystemMediaTransportRejectReason::Unavailable => Self::Unavailable,
            SystemMediaTransportRejectReason::Uncontrollable => Self::Uncontrollable,
            SystemMediaTransportRejectReason::MissingAuthority => Self::MissingAuthority,
        }
    }
}

#[cfg(target_os = "windows")]
pub fn resolve_guarded_command(
    envelope: &MvpDesktopMediaCommandEnvelope,
    current: &PlaybackAuthorityGuard,
    transport_allowed: bool,
    position_ctx: Option<PositionContext>,
) -> Result<(PlaybackAuthorityGuard, SystemMediaTransportCommand), DropReason> {
    let attempt = &envelope.session_key.attempt_key;
    if current.control_authority_revision != attempt.control_authority_revision {
        return Err(DropReason::StaleRevision);
    }
    if current.target != attempt.target || current.remote != attempt.remote {
        return Err(DropReason::ZoneMismatch);
    }
    if current.authority_phase != attempt.authority_phase {
        return Err(DropReason::PhaseBlocked);
    }
    if current.authority_phase == AuthorityLifecyclePhase::Frozen
        && !matches!(
            envelope.command,
            SystemMediaCommand::Play
                | SystemMediaCommand::Next
                | SystemMediaCommand::SeekTo { .. }
                | SystemMediaCommand::SeekBy { .. }
                | SystemMediaCommand::Stop
        )
    {
        return Err(DropReason::PhaseBlocked);
    }
    if !matches!(envelope.command, SystemMediaCommand::Stop) && !transport_allowed {
        return Err(DropReason::Unavailable);
    }
    if matches!(
        envelope.command,
        SystemMediaCommand::SeekTo { .. } | SystemMediaCommand::SeekBy { .. }
    ) && position_ctx.is_some_and(|ctx| !ctx.can_seek)
    {
        return Err(DropReason::Uncontrollable);
    }
    let command = match envelope.command {
        SystemMediaCommand::Play => SystemMediaTransportCommand::Play,
        SystemMediaCommand::Pause => SystemMediaTransportCommand::Pause,
        SystemMediaCommand::Toggle => SystemMediaTransportCommand::Toggle,
        SystemMediaCommand::Stop => SystemMediaTransportCommand::Stop,
        SystemMediaCommand::Next => SystemMediaTransportCommand::Next,
        SystemMediaCommand::Previous => SystemMediaTransportCommand::Previous,
        SystemMediaCommand::SeekTo { position_ms } => SystemMediaTransportCommand::SeekTo {
            position_ms: clamp_absolute_seek(position_ms, position_ctx),
            entry: envelope.session_key.entry.clone(),
        },
        SystemMediaCommand::SeekBy { delta_ms } => SystemMediaTransportCommand::SeekTo {
            position_ms: resolve_relative_seek(position_ctx, delta_ms).ok_or(DropReason::MissingPosition)?,
            entry: envelope.session_key.entry.clone(),
        },
    };
    Ok((current.clone(), command))
}
