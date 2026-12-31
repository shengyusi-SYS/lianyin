//! Display only the output facts that can change the current UI. A roster
//! describes configuration, and a sync snapshot describes the current execution.
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    player_state::{
        DEFAULT_ZONE_ID, ExcludedDeviceInfo, ExclusionReason, OutputFeedback, PreciseSyncFailure, ZoneOutputStatus,
        ZoneSourcePreference, ZoneSyncSnapshot, ZoneTransportPreference,
    },
    zone_control::{ZoneSharedSnapshot, ZoneTarget},
};
use ui_widget::{ThemeToken, tokens};

use crate::{i18n::I18n, ui::player_state_cache::PlayerStateCache};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputSummary {
    System,
    Empty,
    Configured(usize),
    Unavailable,
    ShutdownUnconfirmed,
}

impl OutputSummary {
    fn failure(reason: PreciseSyncFailure) -> Self {
        match reason {
            PreciseSyncFailure::TeardownUnproven => Self::ShutdownUnconfirmed,
            PreciseSyncFailure::NoReadyParticipants | PreciseSyncFailure::AllParticipantsFailed => Self::Unavailable,
        }
    }

    /// Call only with a known configuration. No snapshot alone proves an empty Zone.
    pub(crate) fn new(zone: &str, configured: &[String], sync: Option<&ZoneSyncSnapshot>) -> Self {
        let failure = sync.and_then(|snapshot| snapshot.sync_failure).map(Self::failure);
        if failure == Some(Self::ShutdownUnconfirmed) {
            return Self::ShutdownUnconfirmed;
        }
        if configured.is_empty() && zone != DEFAULT_ZONE_ID {
            return Self::Empty;
        }
        if failure.is_some()
            || sync.is_some_and(|snapshot| {
                !configured.is_empty()
                    && snapshot.excluded_devices.len() >= configured.len()
                    && configured
                        .iter()
                        .all(|id| snapshot.excluded_devices.iter().any(|item| &item.device_id == id))
            })
        {
            return Self::Unavailable;
        }
        if zone == DEFAULT_ZONE_ID {
            Self::System
        } else {
            Self::Configured(configured.len())
        }
    }

    pub(crate) fn from_shared(snapshot: &ZoneSharedSnapshot) -> Self {
        Self::new(&snapshot.target.zone_id, &snapshot.devices, Some(&snapshot.sync))
    }

    pub(crate) fn status_key(self) -> Option<&'static str> {
        match self {
            Self::System | Self::Configured(_) => None,
            _ => Some(self.label_key()),
        }
    }

    pub(crate) fn region_status(self, playing: bool) -> Option<&'static str> {
        self.status_key().or_else(|| playing.then_some("player-playing"))
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Empty => "connection-no-output",
            Self::Unavailable => "connection-outputs-unavailable",
            Self::ShutdownUnconfirmed => "zone-output-teardown-unproven",
            Self::Configured(_) => "zone-clients-output",
            Self::System => "connection-system-output",
        }
    }

    pub(crate) fn label(self, i18n: &I18n) -> String {
        let label = i18n.t(self.label_key());
        match self {
            Self::Configured(count) => format!("{label} · {count}"),
            _ => label,
        }
    }
}

/// A local playback update need not carry a bootstrap version. The current
/// authority summary identifies the matching output snapshot.
fn active_sync<'a>(cache: &'a PlayerStateCache, target: &ZoneTarget) -> Option<&'a ZoneSyncSnapshot> {
    let local = cache.control_authority_snapshot.as_ref()?.local_endpoint_id?;
    let sync = if target.host_endpoint_id == local {
        if !cache.zone_summary_generation_ready(&target.zone_id) {
            return None;
        }
        cache.zone_sync_snapshot(&target.zone_id)?
    } else {
        &cache.shared_snapshot(target)?.sync
    };
    Some(sync)
}

pub(crate) fn output_failure_key(cache: &PlayerStateCache, target: &ZoneTarget) -> Option<&'static str> {
    Some(OutputSummary::failure(active_sync(cache, target)?.sync_failure?).label_key())
}

fn status(sync: &ZoneSyncSnapshot) -> ZoneOutputStatus {
    ZoneOutputStatus::from_execution(
        sync.execution_active,
        sync.sync_failure,
        sync.sync_state,
        sync.excluded_devices.len(),
    )
}

fn feedback_key(feedback: OutputFeedback) -> &'static str {
    match feedback {
        OutputFeedback::HeadphonesDisconnected => "zone-output-headphones-disconnected",
        OutputFeedback::Preparing => "zone-clients-preparing",
        OutputFeedback::Recovering => "zone-output-recovering",
    }
}

pub(crate) fn recovery_key(cache: &PlayerStateCache, target: &ZoneTarget, id: &str) -> Option<&'static str> {
    let sync = active_sync(cache, target)?;
    let item = sync.excluded_devices.iter().find(|item| item.device_id == id)?;
    let status = status(sync);
    if cache.control_authority_snapshot.as_ref()?.local_endpoint_id == Some(target.host_endpoint_id)
        && resume_version(sync, status, item).is_some()
    {
        return Some("zone-output-resume-hint");
    }
    status.feedback(item.feedback).map(feedback_key)
}

fn resume_version(sync: &ZoneSyncSnapshot, status: ZoneOutputStatus, item: &ExcludedDeviceInfo) -> Option<u64> {
    item.resume_version.filter(|_| {
        item.feedback == Some(OutputFeedback::HeadphonesDisconnected)
            && status.is_active()
            && !sync.participants.is_empty()
    })
}

/// Keep row content and the action it authorizes, without the snapshot revision or clock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ZoneSyncDetailView {
    transport: Option<ZoneTransportPreference>,
    source: Option<ZoneSourcePreference>,
    summary: Option<(&'static str, ThemeToken)>,
    max_deviation_ms: Option<u64>,
    devices: Vec<OutputDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutputDetail {
    id: String,
    key: &'static str,
    color: ThemeToken,
    resume_version: Option<u64>,
}

impl ZoneSyncDetailView {
    pub(crate) fn new(configured: &[String], snapshot: Option<&ZoneSyncSnapshot>) -> Self {
        let Some(sync) = snapshot else { return Self::default() };
        let status = status(sync);
        let summary = match status {
            ZoneOutputStatus::Failed(_) => {
                let output = OutputSummary::new(&sync.zone_id, configured, Some(sync));
                (output != OutputSummary::Empty).then_some((output.label_key(), tokens::ZONE_DANGER))
            }
            ZoneOutputStatus::Stabilizing => Some(("zone-sync-stabilizing", tokens::ZONE_SECONDARY)),
            ZoneOutputStatus::Inactive | ZoneOutputStatus::Active => None,
        };
        let mut devices = Vec::new();
        for item in &sync.excluded_devices {
            let (key, color) = match status.feedback(item.feedback) {
                Some(feedback) => (feedback_key(feedback), tokens::ZONE_SECONDARY),
                None => exclusion_tag(item.reason),
            };
            devices.push(OutputDetail {
                id: item.device_id.clone(),
                key,
                color,
                resume_version: resume_version(sync, status, item),
            });
        }
        if status.is_active() {
            for id in &sync.participants {
                if devices.iter().any(|existing| &existing.id == id) {
                    continue;
                }
                let (key, color) = if sync.out_of_sync_devices.contains(id) {
                    ("zone-sync-out-of-sync", tokens::ZONE_DANGER)
                } else {
                    ("zone-active-participants", tokens::ZONE_SUCCESS)
                };
                devices.push(OutputDetail {
                    id: id.clone(),
                    key,
                    color,
                    resume_version: None,
                });
            }
        }
        Self {
            transport: Some(sync.transport_preference),
            source: Some(sync.source_preference),
            summary,
            max_deviation_ms: sync
                .max_deviation_ms
                .filter(|_| status.is_active() && !sync.out_of_sync_devices.is_empty()),
            devices,
        }
    }

    pub(crate) fn device_ids(&self) -> impl Iterator<Item = &String> {
        self.devices.iter().map(|device| &device.id)
    }

    pub(crate) fn source_preference(&self) -> Option<ZoneSourcePreference> {
        self.source
    }

    pub(crate) fn transport_preference(&self) -> Option<ZoneTransportPreference> {
        self.transport
    }

    pub(crate) fn summary_labels(&self, i18n: &I18n) -> Vec<(String, ThemeToken)> {
        let mut labels = Vec::new();
        if let Some((key, color)) = &self.summary {
            labels.push((i18n.t(key), color.clone()));
        }
        if let Some(ms) = self.max_deviation_ms {
            let mut args = FluentArgs::new();
            args.set("ms", ms);
            labels.push((i18n.t_args("zone-sync-max-deviation", &args), tokens::ZONE_DANGER));
        }
        labels
    }

    pub(crate) fn device_tags(&self, id: &str, i18n: &I18n) -> Vec<(String, ThemeToken)> {
        self.devices
            .iter()
            .find(|item| item.id == id)
            .map(|item| (i18n.t(item.key), item.color.clone()))
            .into_iter()
            .collect()
    }

    pub(crate) fn resume_version(&self, id: &str) -> Option<u64> {
        self.devices.iter().find(|item| item.id == id)?.resume_version
    }
}

fn exclusion_tag(reason: ExclusionReason) -> (&'static str, ThemeToken) {
    match reason {
        ExclusionReason::OccupiedOther => ("device-occupied-other", tokens::ZONE_DANGER),
        ExclusionReason::CapabilityMismatch => ("device-capability-mismatch", tokens::ZONE_SECONDARY),
        ExclusionReason::PermissionRevoked => ("zone-sync-permission-revoked", tokens::ZONE_DANGER),
        ExclusionReason::LeaseExpired => ("zone-sync-lease-expired", tokens::ZONE_MUTED),
        ExclusionReason::Disabled => ("zone-sync-device-disabled", tokens::ZONE_MUTED),
        ExclusionReason::RuntimeRouteChanged => ("zone-sync-holder-changed", tokens::ZONE_ACCENT),
        ExclusionReason::Unavailable | ExclusionReason::RemoteDefaultOutputUnavailable => {
            ("zone-sync-unavailable", tokens::ZONE_MUTED)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::build_i18n;
    use lianyin_share::structs::player_state::{ExcludedDeviceInfo, ZoneSyncState};

    #[test]
    fn empty_configuration_and_unconfirmed_shutdown_do_not_compete() {
        let i18n = build_i18n("zh-CN");
        let mut snapshot = ZoneSyncSnapshot {
            zone_id: "room".into(),
            sync_state: ZoneSyncState::Frozen,
            ..Default::default()
        };
        let summary = |sync: &ZoneSyncSnapshot| OutputSummary::new(&sync.zone_id, &[], Some(sync)).label(&i18n);
        assert_eq!(summary(&snapshot), "尚未添加音频输出");
        assert!(
            ZoneSyncDetailView::new(&[], Some(&snapshot))
                .summary_labels(&i18n)
                .is_empty()
        );
        assert_eq!(
            OutputSummary::new(DEFAULT_ZONE_ID, &[], None).label(&i18n),
            "系统默认输出"
        );
        snapshot.sync_failure = Some(PreciseSyncFailure::TeardownUnproven);
        assert_eq!(summary(&snapshot), i18n.t("zone-output-teardown-unproven"));
        let view = ZoneSyncDetailView::new(&[], Some(&snapshot));
        assert_eq!(view.summary_labels(&i18n)[0].0, summary(&snapshot));
    }

    #[test]
    fn detail_shows_only_active_participation_and_localizes_partial_failure() {
        let i18n = build_i18n("en");
        let configured = ["speaker".to_string(), "headset".to_string()];
        let mut snapshot = ZoneSyncSnapshot {
            zone_id: "room".into(),
            sync_state: ZoneSyncState::Degraded,
            participants: vec!["speaker".into()],
            excluded_devices: vec![ExcludedDeviceInfo::new("headset".into(), ExclusionReason::Unavailable)],
            ..Default::default()
        };
        let project = |sync: &ZoneSyncSnapshot| ZoneSyncDetailView::new(&configured, Some(sync));
        assert!(project(&snapshot).device_tags("speaker", &i18n).is_empty());
        snapshot.execution_active = true;
        let view = project(&snapshot);
        assert_eq!(
            view.device_tags("speaker", &i18n)[0].0,
            i18n.t("zone-active-participants")
        );
        assert_eq!(view.device_tags("headset", &i18n)[0].0, i18n.t("zone-sync-unavailable"));
        assert!(view.summary_labels(&i18n).is_empty());
        snapshot.snapshot_version += 1;
        assert_eq!(view, project(&snapshot));
        snapshot.excluded_devices[0].resume_version = Some(6);
        for (feedback, key) in [
            (
                OutputFeedback::HeadphonesDisconnected,
                "zone-output-headphones-disconnected",
            ),
            (OutputFeedback::Preparing, "zone-clients-preparing"),
            (OutputFeedback::Recovering, "zone-output-recovering"),
        ] {
            snapshot.excluded_devices[0].feedback = Some(feedback);
            assert_eq!(project(&snapshot).device_tags("headset", &i18n)[0].0, i18n.t(key));
            assert_eq!(
                project(&snapshot).resume_version("headset"),
                (feedback == OutputFeedback::HeadphonesDisconnected).then_some(6)
            );
        }
        assert_eq!(
            OutputSummary::new("room", &configured, Some(&snapshot)).region_status(true),
            Some("player-playing")
        );
        snapshot.out_of_sync_devices.push("speaker".into());
        snapshot.max_deviation_ms = Some(33);
        let view = project(&snapshot);
        assert_eq!(
            view.device_tags("speaker", &i18n),
            vec![(i18n.t("zone-sync-out-of-sync"), tokens::ZONE_DANGER)]
        );
        assert_eq!(view.summary_labels(&i18n).len(), 1);
        snapshot.execution_active = false;
        snapshot.excluded_devices[0].feedback = Some(OutputFeedback::HeadphonesDisconnected);
        let paused = project(&snapshot);
        assert_eq!(
            paused.device_tags("headset", &i18n)[0].0,
            i18n.t("zone-output-headphones-disconnected")
        );
        assert_eq!(paused.resume_version("headset"), None);
    }
}
