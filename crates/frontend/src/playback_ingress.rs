//! Runtime adoption of playback facts and one coherent UI installation.
//! State history never enters the effect FIFO; command results retain their original channel.
pub(crate) mod interests;
pub(crate) mod recovery;
use crate::display_invalidation::DisplayInvalidation;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use bevy::prelude::*;
use interests::ZoneInterestPublisher;
use lianyin_share::structs::{
    emit::{Emt, LyricsAuthEpochChangedMsg, MusicMetadataUpdatedMsg, PlaybackBaselineRefreshedMsg},
    invoke::Ivk,
    music::{MusicId, MusicMeta},
    player_state::ZoneInfo,
    resource::MusicIdentityRedirect,
};
use recovery::PlaybackRecovery;
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
};

use crate::{
    playback_state::{PlaybackFacts, PlaybackStateStore},
    ui::{
        playback_projection::current_zone::{CurrentZonePlaybackProjection, refresh_current_zone_projection_resource},
        player_state_cache::PlayerStateCache,
        ui_event::{
            AudioInputsChangedEvent, ControlAuthorityChanged, LyricsAuthEpochChanged, MusicMetadataUpdated,
            PlayerStateChange, ZoneListChanged, ZoneSharedStateChanged, ZoneSyncChanged,
        },
    },
};

/// Only display payloads needed by existing consumers, accumulated until UI consumption.
/// Distinct identities remain separate; repeated updates replace their earlier payload.
#[derive(Default)]
struct PendingNotices {
    roster: Option<Vec<ZoneInfo>>,
    metadata: HashMap<MusicId, MusicMeta>,
    redirects: HashMap<MusicId, MusicIdentityRedirect>,
    catalog_changed: bool,
    lyrics: HashMap<String, LyricsAuthEpochChangedMsg>,
    baseline: Option<PlaybackBaselineRefreshedMsg>,
}

#[derive(Resource, Default)]
pub(crate) struct PlaybackIngress {
    store: PlaybackStateStore,
    pending: Arc<Mutex<PendingNotices>>,
    last_notified: Option<Arc<PlaybackFacts>>,
    pub(crate) recovery: PlaybackRecovery,
    pub(crate) display: DisplayInvalidation,
}

#[derive(Default)]
pub(crate) struct RuntimeInputs {
    pub(crate) backend: Option<mpsc::WeakSender<Ivk>>,
    pub(crate) interests: Option<ZoneInterestPublisher>,
    pub(crate) visibility: Option<watch::Receiver<crate::application_visibility::ActivityVisibilityState>>,
    pub(crate) ui_wake: Option<lianyin_share::frontend_wake::FrontendWakeHandle>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(crate) wake: Option<crate::plugin::desktop_wake::LatestPlaybackWake>,
}

impl PlaybackIngress {
    pub(crate) fn store(&self) -> PlaybackStateStore {
        self.store.clone()
    }
}

pub(crate) fn spawn(
    runtime: &Handle,
    mut source: mpsc::UnboundedReceiver<Emt>,
    inputs: RuntimeInputs,
) -> (PlaybackIngress, mpsc::UnboundedReceiver<Emt>) {
    let ingress = PlaybackIngress::default();
    let store = ingress.store.clone();
    let pending = ingress.pending.clone();
    let recovery = ingress.recovery.clone();
    let display = ingress.display.clone();
    let (effects, receiver) = mpsc::unbounded_channel();
    runtime.spawn(async move {
        // Watch's version tracks real adoption without retaining an extra facts
        // snapshot and forcing a copy-on-write clone on every publication.
        let mut ui_changes = inputs.ui_wake.as_ref().map(|_| store.subscribe());
        let mut visibility = inputs
            .visibility
            .unwrap_or_else(crate::application_visibility::subscribe);
        let apply_visibility = |state| {
            recovery.visibility(state);
            if let Some(interests) = &inputs.interests {
                interests.set_visible(state.visibility() != crate::application_visibility::ActivityVisibility::Hidden);
            }
        };
        apply_visibility(*visibility.borrow_and_update());
        let ingest = async {
            loop {
                tokio::select! {
                    changed = visibility.changed() => {
                        if changed.is_err() { break; }
                        apply_visibility(*visibility.borrow_and_update());
                    }
                    next = source.recv() => {
                        let Some(event) = next else { break };
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        let before = store.snapshot();
                        let completion = matches!(&event, Emt::PlaybackBaselineRefreshed(message) if recovery.accepts(message.request_id));
                        let display_hint = matches!(&event, Emt::ClientDiscovered(_) | Emt::ClientExpired(_) | Emt::RemoteBrowseSourcesChanged(_) | Emt::DevicesChanged(_));
                        let effect = receive(&store, &pending, &recovery, &display, event);
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        if let Some(wake) = &inputs.wake {
                            wake.published(&before, &store.snapshot(), completion);
                            if display_hint { wake.display_invalidated(); }
                        }
                        let effect_ready = effect.is_some();
                        if let Some(effect) = effect
                            && effects.send(effect).is_err() { break; }
                        let facts_changed = ui_changes.as_mut().is_some_and(|changes| {
                            let changed = changes.has_changed().unwrap_or(false);
                            if changed { changes.borrow_and_update(); }
                            changed
                        });
                        if (facts_changed || effect_ready || completion || display_hint)
                            && visibility.borrow().visibility() != crate::application_visibility::ActivityVisibility::Hidden
                            && let Some(wake) = &inputs.ui_wake
                            && let Err(error) = wake.wake() {
                                debug!(%error, "UI publication awaits frontend wake registration");
                            }
                    }
                }
            }
        };
        let recover = async {
            if let Some(backend) = inputs.backend {
                recovery.run(backend).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = effects.closed() => {},
            _ = ingest => {},
            _ = recover => {},
        }
    });
    (ingress, receiver)
}

fn receive(
    store: &PlaybackStateStore,
    pending: &Mutex<PendingNotices>,
    recovery: &PlaybackRecovery,
    display: &DisplayInvalidation,
    event: Emt,
) -> Option<Emt> {
    #[cfg(feature = "perf-probe")]
    crate::plugin::runtime_profile::details::record_ingress_event(&event);
    // Capture fact adoption and its display payload together. No lock is held
    // across async IO or World observers.
    let mut notices = pending.lock().unwrap_or_else(PoisonError::into_inner);
    match event {
        Emt::ClientDiscovered(_) => display.clients_changed(false),
        Emt::ClientExpired(_) => display.clients_changed(false),
        Emt::RemoteBrowseSourcesChanged(_) => display.browse_sources_changed(),
        Emt::DevicesChanged(_) => display.devices_changed(),
        effect @ (Emt::AccessResponseReceived(_) | Emt::AccessRevoked(_) | Emt::RelationshipConvergenceChanged(_)) => {
            display.clients_changed(true);
            return Some(effect);
        }
        effect @ Emt::PendingRequestsChanged(_) => {
            display.clients_changed(false);
            return Some(effect);
        }
        Emt::PlaybackBaselineRefreshed(completion) => {
            if recovery.accepts(completion.request_id) {
                notices.baseline = Some(completion);
            }
        }
        Emt::ControlAuthorityChanged(publication) => {
            store.update(|facts| {
                let applied = facts.apply_control_authority_publication(&publication);
                ((), applied)
            });
        }
        Emt::ZoneSyncChanged(message) => {
            store.update(|facts| {
                let applied = facts.apply_zone_sync_snapshot(&message.snapshot);
                ((), applied)
            });
        }
        Emt::PlayerStateChanged(state) => {
            store.update(|facts| {
                let applied = facts.apply_player_state_change(&state);
                ((), applied)
            });
        }
        Emt::AudioInputsChanged(snapshot) => {
            store.update(|facts| {
                let applied = facts.apply_audio_inputs(snapshot);
                ((), applied)
            });
        }
        Emt::ZoneSharedObservationChanged(observation) => {
            store.update(|facts| {
                let applied = facts.apply_shared_observation(&observation);
                ((), applied)
            });
        }
        Emt::ZoneListChanged(zones) => {
            store.update(|facts| {
                facts.apply_zone_roster(&zones);
                ((), true)
            });
            notices.roster = Some(zones);
        }
        Emt::MusicMetadataUpdated(message) => {
            notices.catalog_changed |= !message.covers_only || !message.redirects.is_empty();
            store.update(|facts| {
                facts.apply_music_metadata_updated(&message.metas);
                ((), true)
            });
            for meta in message.metas {
                notices.metadata.insert(meta.id.clone(), meta);
            }
            for redirect in message.redirects {
                // A later identity confirmation supersedes earlier display data
                // for its old ID. A subsequent real update for that ID can still win.
                notices.metadata.remove(&redirect.previous_id);
                notices.redirects.insert(redirect.previous_id.clone(), redirect);
            }
        }
        Emt::LyricsAuthEpochChanged(message) => {
            store.update(|facts| {
                facts.apply_lyrics_auth_epoch_changed(&message.endpoint_id, message.epoch);
                ((), true)
            });
            let entry = notices
                .lyrics
                .entry(message.endpoint_id.clone())
                .or_insert_with(|| message.clone());
            if message.epoch > entry.epoch {
                *entry = message;
            }
        }
        effect => return Some(effect),
    }
    None
}

pub(crate) fn apply_latest_playback(world: &mut World) {
    // The enclosing Bevy system span also includes the exclusive-system flush.
    // Keep its body and publication handoff distinguishable in opt-in traces.
    #[cfg(feature = "perf-probe")]
    let _body = info_span!("playback_adopt_body").entered();
    if !world.contains_resource::<PlaybackIngress>() {
        return;
    }
    if !world.contains_resource::<DisplayInvalidation>() {
        let display = world.resource::<PlaybackIngress>().display.clone();
        world.insert_resource(display);
    }
    #[cfg(feature = "perf-probe")]
    let observed = crate::plugin::runtime_profile::details::active(world);
    #[cfg(feature = "perf-probe")]
    let total_start = observed.then(std::time::Instant::now);
    #[cfg(feature = "perf-probe")]
    let (scope_ms, changed_ms, previous_drop_ms, changed) = (
        std::cell::Cell::new(0.0),
        std::cell::Cell::new(0.0),
        std::cell::Cell::new(0.0),
        std::cell::Cell::new(false),
    );
    world.resource_scope(|world, mut ingress: Mut<PlaybackIngress>| {
        #[cfg(feature = "perf-probe")]
        let _scope_watch = crate::plugin::runtime_profile::details::ScopeWatch::new(observed, &scope_ms);
        let (facts, notices) = {
            let mut pending = {
                #[cfg(feature = "perf-probe")]
                let _wait = info_span!("playback_adopt_pending_lock").entered();
                ingress.pending.lock().unwrap_or_else(PoisonError::into_inner)
            };
            let facts = {
                #[cfg(feature = "perf-probe")]
                let _snapshot = info_span!("playback_adopt_snapshot").entered();
                ingress.store.snapshot()
            };
            (facts, std::mem::take(&mut *pending))
        };
        let previous = ingress.last_notified.replace(facts.clone());
        let empty = PlaybackFacts::default();
        let before = previous.as_deref().unwrap_or(&empty);
        if previous.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, &facts))
            && notices.roster.is_none()
            && notices.metadata.is_empty()
            && notices.redirects.is_empty()
            && notices.lyrics.is_empty()
            && notices.baseline.is_none()
        {
            return;
        }
        #[cfg(feature = "perf-probe")]
        let _changed = info_span!("playback_adopt_changed").entered();
        #[cfg(feature = "perf-probe")]
        let change_start = observed.then(std::time::Instant::now);
        #[cfg(feature = "perf-probe")]
        changed.set(true);
        let shared = facts.changed_observation_targets(before);
        let current_changed = !world.contains_resource::<CurrentZonePlaybackProjection>()
            || before.effective_current_target() != facts.effective_current_target()
            || before.effective_current_state() != facts.effective_current_state()
            || before.effective_current_hydration_state() != facts.effective_current_hydration_state()
            || before.current_playback_guard() != facts.current_playback_guard()
            || before
                .control_authority_snapshot
                .as_ref()
                .map(|authority| authority.control_authority_revision)
                != facts
                    .control_authority_snapshot
                    .as_ref()
                    .map(|authority| authority.control_authority_revision)
            || facts
                .effective_current_zone_id()
                .is_some_and(|zone| before.zone_sync_snapshot(zone) != facts.zone_sync_snapshot(zone))
            || facts
                .effective_current_target()
                .is_some_and(|target| shared.contains(target));
        if !world.contains_resource::<PlayerStateCache>() {
            world.insert_resource(PlayerStateCache::with_store(ingress.store.clone()));
        }
        world.resource_mut::<PlayerStateCache>().install_facts(facts.clone());
        if current_changed {
            refresh_current_zone_projection_resource(world);
        }

        // Existing consumers see one already-installed cache + projection.
        // Direct UI reads still adopt facts through the normal cache methods.
        world.resource_mut::<PlayerStateCache>().installing_publication = true;
        for (zone, snapshot) in &facts.audio_inputs_by_zone {
            if before.audio_inputs_version(zone) != facts.audio_inputs_version(zone) {
                world.trigger(AudioInputsChangedEvent(snapshot.clone()));
            }
        }
        if before.control_authority_publication != facts.control_authority_publication
            && let Some(publication) = &facts.control_authority_publication
        {
            world.trigger(ControlAuthorityChanged {
                publication_revision: publication.publication_revision,
                snapshot: publication.snapshot.clone(),
            });
        }
        for (zone, snapshot) in &facts.zone_sync_snapshots {
            if before.zone_sync_snapshots.get(zone) != Some(snapshot) {
                world.trigger(ZoneSyncChanged {
                    snapshot: snapshot.clone(),
                });
            }
        }
        if let Some(zones) = notices.roster {
            world.trigger(ZoneListChanged { zones });
        }
        for (zone, state) in &facts.states_by_zone {
            if before.states_by_zone.get(zone) != Some(state) {
                world.trigger(PlayerStateChange {
                    state: state.clone(),
                    cache_already_applied: true,
                });
            }
        }
        for target in shared {
            world.trigger(ZoneSharedStateChanged { target });
        }
        if !notices.metadata.is_empty() || !notices.redirects.is_empty() {
            world.trigger(MusicMetadataUpdated(MusicMetadataUpdatedMsg {
                metas: notices.metadata.into_values().collect(),
                redirects: notices.redirects.into_values().collect(),
                covers_only: !notices.catalog_changed,
            }));
        }
        for message in notices.lyrics.into_values() {
            world.trigger(LyricsAuthEpochChanged(message));
        }
        world.resource_mut::<PlayerStateCache>().installing_publication = false;
        if let Some(completion) = notices.baseline {
            let accepted = world.resource::<PlayerStateCache>().baseline_is_installed(&completion);
            if ingress.recovery.installed(completion.request_id, accepted)
                && accepted
                && let Some(mut clock) =
                    world.get_resource_mut::<crate::ui::playback_display_clock::PlaybackDisplayClock>()
            {
                clock.confirm_baseline_install();
            }
        }
        #[cfg(feature = "perf-probe")]
        if let Some(start) = change_start {
            changed_ms.set(start.elapsed().as_secs_f64() * 1000.0);
            drop(_changed);
            let start = std::time::Instant::now();
            drop(previous);
            previous_drop_ms.set(start.elapsed().as_secs_f64() * 1000.0);
        }
    });
    #[cfg(feature = "perf-probe")]
    if let Some(start) = total_start {
        crate::plugin::runtime_profile::details::record_ingress(
            world,
            crate::plugin::runtime_profile::details::IngressTimes {
                total_ms: start.elapsed().as_secs_f64() * 1000.0,
                scope_body_ms: scope_ms.get(),
                changed_ms: changed_ms.get(),
                previous_drop_ms: previous_drop_ms.get(),
                changed: changed.get(),
            },
        );
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod ui_wake_tests;

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod wake_tests;
