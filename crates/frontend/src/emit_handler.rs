#[cfg(test)]
use anyhow::Result;
use bevy::{
    app::{App, Plugin, Update},
    ecs::schedule::IntoScheduleConfigs,
    ecs::system::{Commands, ResMut},
    prelude::Resource,
};
use lianyin_share::structs::emit::Emt;
#[cfg(test)]
use lianyin_share::structs::invoke::GetDiscoveredClientsReturn;
use lianyin_share::structs::invoke::InvokeSenderTrait;
use std::collections::{HashMap, HashSet};
use tracing::{debug, info, warn};

use lianyin_share::structs::emit::DeviceRestoreChangeScope;

use crate::{
    ResourceClientCtx,
    display_invalidation::{DisplayInvalidation, DisplayRead},
    plugin::AsyncTask,
    ui::{playback_display_clock::PlaybackDisplayClockSet, ui_event::*},
};

#[derive(Resource, Default)]
pub(crate) struct FrontendNetworkRefreshState {
    latest_requested_generation: u64,
    latest_applied_generation: u64,
    in_flight: Option<u64>,
    dirty: bool,
    refresh_pending: bool,
    applied_clients: Option<(DisplayRead, ClientSnapshot)>,
}

impl FrontendNetworkRefreshState {
    pub(crate) fn clients(&self) -> Option<&[lianyin_share::structs::invoke::DiscoveredClientInfo]> {
        self.shared_clients().map(AsRef::as_ref)
    }

    pub(crate) fn shared_clients(&self) -> Option<&ClientSnapshot> {
        let (read, clients) = self.applied_clients.as_ref()?;
        read.is_current().then_some(clients)
    }
}

pub(crate) fn current_discovered_clients(
    world: &bevy::prelude::World,
) -> Option<&[lianyin_share::structs::invoke::DiscoveredClientInfo]> {
    world.get_resource::<FrontendNetworkRefreshState>()?.clients()
}

pub(crate) fn remote_musiclist_source_unavailable(world: &bevy::prelude::World, endpoint: &str) -> bool {
    current_discovered_clients(world)
        .is_some_and(|clients| crate::ui::ui_event::remote_musiclist_source_unavailable(clients, endpoint))
}

const EMIT_DRAIN_BUDGET_PER_UPDATE: usize = 32;

#[derive(Resource)]
struct EmitDrainTelemetry {
    budget: usize,
    backlog_active: bool,
    backlog_peak: usize,
    drained_total: usize,
}

impl Default for EmitDrainTelemetry {
    fn default() -> Self {
        #[cfg(feature = "perf-probe")]
        let unlimited = std::env::var("LIANYIN_PERF_EMIT_BUDGET").as_deref() == Ok("0");
        #[cfg(not(feature = "perf-probe"))]
        let unlimited = false;
        Self {
            budget: if unlimited {
                usize::MAX
            } else {
                EMIT_DRAIN_BUDGET_PER_UPDATE
            },
            backlog_active: false,
            backlog_peak: 0,
            drained_total: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DeviceRestoreScopeRefresh {
    refresh_generation: u64,
    last_applied_share_revision: u64,
}

#[derive(Resource, Default)]
pub(crate) struct DeviceRestoreRefreshState {
    pub(crate) scopes: HashMap<DeviceRestoreChangeScope, DeviceRestoreScopeRefresh>,
    terminal_toasts: HashSet<(String, u64)>,
    mutation_generations: HashMap<DeviceRestoreChangeScope, u64>,
    force_revoke_retryable_devices: HashSet<String>,
}

impl DeviceRestoreRefreshState {
    pub(crate) fn reserve(&mut self, scope: &DeviceRestoreChangeScope) -> Option<u64> {
        let current = self.scopes.get(scope).copied().unwrap_or_default();
        let Some(next) = current.refresh_generation.checked_add(1) else {
            self.invalidate_scope(scope);
            return None;
        };
        self.scopes.insert(
            scope.clone(),
            DeviceRestoreScopeRefresh {
                refresh_generation: next,
                ..current
            },
        );
        Some(next)
    }

    pub(crate) fn begin_mutation(&mut self, scope: &DeviceRestoreChangeScope) -> Option<u64> {
        let generation = self.reserve(scope)?;
        self.mutation_generations.insert(scope.clone(), generation);
        Some(generation)
    }

    pub(crate) fn reserve_event(&mut self, scope: &DeviceRestoreChangeScope) -> Option<u64> {
        self.reserve(scope)
    }

    pub(crate) fn should_apply_final_snapshot(
        &mut self,
        scope: &DeviceRestoreChangeScope,
        generation: u64,
        authority_revision: Option<u64>,
    ) -> bool {
        let Some(current) = self.scopes.get_mut(scope) else {
            return false;
        };
        if current.refresh_generation != generation
            || authority_revision.is_some_and(|revision| revision < current.last_applied_share_revision)
        {
            return false;
        }
        if let Some(authority_revision) = authority_revision {
            current.last_applied_share_revision = authority_revision;
        }
        true
    }

    fn mutation_is_current(&self, scope: &DeviceRestoreChangeScope, generation: u64) -> bool {
        self.mutation_generations.get(scope) == Some(&generation)
    }

    pub(crate) fn mark_force_revoke_retryable(&mut self, scope: &DeviceRestoreChangeScope, generation: u64) -> bool {
        if !self.mutation_is_current(scope, generation) {
            return false;
        }
        let DeviceRestoreChangeScope::LocalDevice { stable_device_id } = scope else {
            return false;
        };
        self.force_revoke_retryable_devices.insert(stable_device_id.clone());
        true
    }

    pub(crate) fn clear_force_revoke_retryable(&mut self, scope: &DeviceRestoreChangeScope, generation: u64) -> bool {
        if !self.mutation_is_current(scope, generation) {
            return false;
        }
        if let DeviceRestoreChangeScope::LocalDevice { stable_device_id } = scope {
            self.force_revoke_retryable_devices.remove(stable_device_id);
        }
        true
    }

    pub(crate) fn finish_mutation(&mut self, scope: &DeviceRestoreChangeScope, generation: u64) -> bool {
        if !self.mutation_is_current(scope, generation) {
            return false;
        }
        self.mutation_generations.remove(scope);
        true
    }

    fn invalidate_scope(&mut self, scope: &DeviceRestoreChangeScope) {
        self.scopes.remove(scope);
        self.mutation_generations.remove(scope);
        if let DeviceRestoreChangeScope::LocalDevice { stable_device_id } = scope {
            self.force_revoke_retryable_devices.remove(stable_device_id);
        }
    }

    pub(crate) fn force_revoke_retryable(&self, stable_device_id: &str) -> bool {
        self.force_revoke_retryable_devices.contains(stable_device_id)
    }

    pub(crate) fn force_revoke_retryable_devices(&self) -> HashSet<String> {
        self.force_revoke_retryable_devices.clone()
    }

    pub(crate) fn should_show_terminal_toast(&mut self, stable_device_id: &str, terminal_revision: u64) -> bool {
        self.terminal_toasts
            .insert((stable_device_id.to_string(), terminal_revision))
    }
}

fn reserve_network_refresh_generation(state: &mut FrontendNetworkRefreshState) -> u64 {
    state.latest_requested_generation = state.latest_requested_generation.saturating_add(1);
    state.latest_requested_generation
}

fn should_apply_network_refresh_result(state: &mut FrontendNetworkRefreshState, generation: u64) -> bool {
    if generation != state.latest_requested_generation {
        return false;
    }
    state.latest_applied_generation = generation;
    true
}

fn try_recv_with_budget<T>(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<T>,
    budget: usize,
) -> impl Iterator<Item = T> + '_ {
    std::iter::from_fn(move || receiver.try_recv().ok()).take(budget)
}

fn record_emit_drain_batch(
    telemetry: &mut EmitDrainTelemetry,
    pending_before: usize,
    processed: usize,
    pending_after: usize,
) {
    if pending_before > telemetry.budget && !telemetry.backlog_active {
        telemetry.backlog_active = true;
        telemetry.backlog_peak = pending_before;
        telemetry.drained_total = 0;
        info!(
            pending = pending_before,
            budget = telemetry.budget,
            "Emit backlog draining"
        );
    }

    if !telemetry.backlog_active {
        return;
    }

    telemetry.backlog_peak = telemetry.backlog_peak.max(pending_before);
    telemetry.drained_total = telemetry.drained_total.saturating_add(processed);
    if pending_after == 0 {
        info!(
            drained_total = telemetry.drained_total,
            backlog_peak = telemetry.backlog_peak,
            "Emit backlog drained"
        );
        telemetry.backlog_active = false;
    }
}

#[cfg(test)]
fn build_network_relationship_refresh_snapshot(
    clients_result: Result<GetDiscoveredClientsReturn>,
    refresh_pending: bool,
) -> Option<NetworkRelationshipsRefreshed> {
    let clients = clients_result.ok()?.into();
    Some(NetworkRelationshipsRefreshed {
        clients,
        refresh_pending,
        read: DisplayRead::default(),
    })
}

pub struct EmitHandlerPlugin;
impl Plugin for EmitHandlerPlugin {
    fn build(&self, app: &mut App) {
        if let Some(ingress) = app.world().get_resource::<crate::playback_ingress::PlaybackIngress>() {
            app.insert_resource(ingress.display.clone());
        }
        app.init_resource::<DisplayInvalidation>()
            .init_resource::<FrontendNetworkRefreshState>()
            .init_resource::<DeviceRestoreRefreshState>()
            .init_resource::<EmitDrainTelemetry>()
            .add_message::<bevy::window::RequestRedraw>()
            .add_observer(on_network_refresh_requested)
            .add_systems(
                Update,
                (crate::playback_ingress::apply_latest_playback, emit_handler_system)
                    .chain()
                    .in_set(PlaybackDisplayClockSet::Ingest),
            );

        info!("EmitHandlerPlugin initialized");
    }
}

#[derive(bevy::prelude::Event)]
pub(crate) struct NetworkRefreshRequested {
    refresh_pending: bool,
}

pub(crate) fn request_client_snapshot(commands: &mut Commands) {
    commands.trigger(NetworkRefreshRequested { refresh_pending: false });
}

fn on_network_refresh_requested(
    event: bevy::prelude::On<NetworkRefreshRequested>,
    mut commands: Commands,
    mut state: ResMut<FrontendNetworkRefreshState>,
    source: bevy::prelude::Res<DisplayInvalidation>,
) {
    spawn_network_relationship_refresh(&mut commands, &mut state, event.refresh_pending, source.client_read());
}

fn spawn_network_relationship_refresh(
    commands: &mut Commands,
    refresh_state: &mut FrontendNetworkRefreshState,
    refresh_pending: bool,
    read: DisplayRead,
) {
    refresh_state.refresh_pending |= refresh_pending;
    let generation = reserve_network_refresh_generation(refresh_state);
    if refresh_state.in_flight.is_some() {
        refresh_state.dirty = true;
        return;
    }
    refresh_state.in_flight = Some(generation);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let clients_result = ivk.get_discovered_clients().await.map(ClientSnapshot::from);
        let mut cq = bevy::ecs::world::CommandQueue::default();
        cq.push(move |world: &mut bevy::prelude::World| {
            let Some(mut state) = world.get_resource_mut::<FrontendNetworkRefreshState>() else {
                return;
            };
            if state.in_flight != Some(generation) {
                return;
            }
            state.in_flight = None;
            let current = read.is_current() && should_apply_network_refresh_result(&mut state, generation);
            let follow_up = std::mem::take(&mut state.dirty);
            let refresh_pending = state.refresh_pending;
            if !follow_up {
                state.refresh_pending = false;
            }
            if current && let Ok(clients) = &clients_result {
                state.applied_clients = Some((read.clone(), clients.clone()));
            }
            drop(state);
            if current {
                match clients_result {
                    Ok(clients) => world.trigger(NetworkRelationshipsRefreshed {
                        clients,
                        refresh_pending,
                        read,
                    }),
                    Err(error) => warn!(%error, "network relationship lookup failed; retaining presentation"),
                }
            }
            if follow_up {
                world.commands().trigger(NetworkRefreshRequested { refresh_pending });
            }
        });
        Ok(cq)
    }));
}

fn emit_handler_system(
    mut commands: Commands,
    mut ctx: ResMut<ResourceClientCtx>,
    mut network_refresh_state: ResMut<FrontendNetworkRefreshState>,
    mut device_restore_refresh_state: ResMut<DeviceRestoreRefreshState>,
    mut emit_drain_telemetry: ResMut<EmitDrainTelemetry>,
    source: bevy::prelude::Res<DisplayInvalidation>,
    mut redraw: bevy::prelude::MessageWriter<bevy::window::RequestRedraw>,
) {
    let emt_rx = &mut ctx.emt_rx;
    let pending_before = emt_rx.len();
    let mut processed = 0;
    let mut network_refresh = None;
    for emt in try_recv_with_budget(emt_rx, emit_drain_telemetry.budget) {
        processed += 1;
        tracing::trace!(variant = emt.variant_name(), "Emit received");
        match emt {
            Emt::AudioSourcesChanged(()) => {
                commands.trigger(AudioSourcesChangedEvent);
            }
            Emt::AudioInputsChanged(inputs) => {
                commands.trigger(AudioInputsChangedEvent(inputs));
            }
            Emt::LibScanProcess(msg) => {
                commands.trigger(ScanProgress {
                    t: ScanProgressType::Library(msg),
                });
            }
            Emt::MusicScanProcess(msg) => {
                commands.trigger(ScanProgress {
                    t: ScanProgressType::Music(msg),
                });
            }
            // PlaybackIngress adopts these before UI effects are delivered.
            Emt::PlayerStateChanged(_)
            | Emt::ZoneSyncChanged(_)
            | Emt::ZoneSharedObservationChanged(_)
            | Emt::ControlAuthorityChanged(_)
            | Emt::ZoneListChanged(_)
            | Emt::MusicMetadataUpdated(_)
            | Emt::LyricsAuthEpochChanged(_) => {}
            Emt::PlaybackBaselineRefreshed(_) => {}
            Emt::PlaylistsChanged(playlists) => {
                commands.trigger(SetLeftPlaylists(playlists));
            }
            Emt::MusiclistChanged(msg) => {
                commands.trigger(MusiclistChangedEvent(msg));
            }
            // Display hints belong to the source receiver, before UI CQ adoption.
            Emt::ClientDiscovered(_)
            | Emt::ClientExpired(_)
            | Emt::RemoteBrowseSourcesChanged(_)
            | Emt::DevicesChanged(_) => {}
            Emt::DiscoveryCandidatesChanged(change) => {
                commands.trigger(DiscoveryCandidatesChanged(change));
            }
            Emt::AssistedActivationChanged(view) => {
                commands.trigger(AssistedActivationChanged(view));
            }
            Emt::CommercialAuthorizationChanged(view) => {
                commands.trigger(CommercialAuthorizationChanged(view));
            }
            Emt::DeviceRestoreChanged(msg) => {
                debug!(scope = ?msg.scope, share_revision = msg.share_revision, "device restore scope invalidated");
                if let Some(refresh_generation) = device_restore_refresh_state.reserve_event(&msg.scope) {
                    commands.trigger(DeviceRestoreChanged {
                        message: msg,
                        refresh_generation,
                    });
                } else {
                    warn!(scope = ?msg.scope, "device restore refresh generation overflow; rebuilding settings state");
                    commands.trigger(DevicesChanged);
                }
            }
            Emt::Warning(msg) => {
                debug!(i18n_key = %msg.i18n_key, "backend warning received");
                commands.trigger(WarningEvent {
                    i18n_key: msg.i18n_key,
                    args: msg.args,
                });
            }
            Emt::SourceSharingHint(hint) => {
                commands.trigger(SourceSharingHint(hint));
            }
            Emt::FavoritedContentUpdated(msg) => {
                info!(content_type = ?msg.content_type, update_kind = ?msg.update_kind, "favorited content updated");
                commands.trigger(FavoritedContentChanged(msg));
            }
            Emt::CatalogScopeChanged(msg) => commands.trigger(CatalogScopeChanged(msg)),
            Emt::CatalogPositionsChanged(msg) => commands.trigger(CatalogPositionsChanged(msg)),
            Emt::CatalogUpdateChanged(view) => commands.trigger(CatalogUpdateChanged(view)),
            Emt::SharingSettingsChanged(settings) => {
                info!("sharing settings changed");
                commands.trigger(SharingSettingsUpdated(settings));
            }
            // 访问请求相关
            Emt::AccessRequestReceived(msg) => {
                info!(request_id = %msg.request_id, requester = %msg.requester_name, "access request received");
                commands.trigger(AccessRequestReceived(msg));
            }
            Emt::AccessResponseReceived(msg) => {
                info!(request_id = %msg.request_id, accepted = msg.accepted, "access response received");
                if !msg.accepted {
                    commands.trigger(crate::ui::ui_event::WarningEvent {
                        i18n_key: "settings-network-access-declined".into(),
                        args: [("peer".into(), msg.responder_name.clone())].into(),
                    });
                }
                commands.trigger(AccessResponseReceived(msg));
                network_refresh = Some(true);
            }
            Emt::AccessRevoked(msg) => {
                info!(revoker = %msg.revoker_name, "access revoked by remote");
                commands.trigger(AccessRevokedEvent(msg));
                network_refresh = Some(true);
            }
            Emt::PendingRequestsChanged(msg) => {
                info!(count = msg.count, "pending requests changed");
                commands.trigger(PendingRequestsChanged { count: msg.count });
                network_refresh.get_or_insert(false);
            }
            Emt::PendingHwOccupyClaimsChanged(msg) => {
                info!(count = msg.count, "pending hw occupy claims changed");
                commands.trigger(PendingHwOccupyClaimsChanged { count: msg.count });
            }
            Emt::ZoneMembersChanged(target) => {
                commands.trigger(ZoneMembersChanged { target });
            }
            Emt::RelationshipConvergenceChanged(msg) => {
                info!(
                    endpoint_id = %msg.endpoint_id,
                    operation_id = %msg.operation_id,
                    status = ?msg.status,
                    "relationship convergence changed"
                );
                commands.trigger(RelationshipConvergenceChanged(msg));
                network_refresh = Some(true);
            }
            Emt::PairingProgress(msg) => {
                commands.trigger(crate::ui::view::settings::PairingProgress(msg));
            }
            Emt::PairingEnded(msg) => {
                info!(endpoint_id = %msg.endpoint_id, reason = ?msg.reason, "pairing ended");
            }
            Emt::RootScanActivityChanged(id) => commands.trigger(RootScanActivityChanged(id)),
            Emt::LibraryScrapeStatsProgress(msg) => {
                tracing::trace!(root_library_id = %msg.snapshot.root_library_id, complete = msg.is_complete, "library scrape stats progress");
                commands.trigger(LibraryScrapeStatsProgressEvent(msg));
            }
            Emt::LibScrapeReadyChanged(libs) => {
                tracing::debug!(count = libs.len(), "lib scrape_ready changed");
                commands.trigger(LibScrapeReadyChanged(libs));
            }
            Emt::RemoteLibraryReadProgress(msg) => {
                commands.trigger(RemoteLibraryReadProgressEvent(msg));
            }
            Emt::RemoteCoversDownloaded(msg) => {
                tracing::debug!(count = msg.cover_hashes.len(), "remote covers downloaded");
                commands.trigger(RemoteCoversDownloaded(msg));
            }
            Emt::LocalIdentityChanged(info) => {
                info!(public_key = %info.public_key, display_name = %info.display_name, "Local identity changed");
                commands.trigger(LocalIdentityChanged { info });
            }
            Emt::PeerIdentityChanged(msg) => {
                info!(endpoint_id = %msg.endpoint_id, display_name = %msg.display_name, "Peer identity changed");
                commands.trigger(PeerIdentityChanged {
                    endpoint_id: msg.endpoint_id,
                    display_name: msg.display_name,
                    device_type: msg.device_type,
                });
            }
            Emt::AppLifecycleChanged(lifecycle) => {
                info!(?lifecycle, "App lifecycle changed");
                commands.trigger(crate::lifecycle::AppLifecycleChanged { lifecycle });
            }
            Emt::BlockingStartupError(error) => {
                commands.trigger(crate::lifecycle::BlockingStartupErrorChanged { error });
            }
            Emt::IrohRelayStatusChanged(status) => {
                commands.trigger(crate::ui::view::settings::IrohRelayStatusChanged(status));
            }
            Emt::NetworkStatusChanged(status) => {
                commands.trigger(crate::lifecycle::NetworkStatusChangedEvent { status });
            }
        }
    }
    let pending = source.take();
    if pending.devices {
        commands.trigger(DevicesChanged);
    }
    if pending.clients || network_refresh.is_some() {
        spawn_network_relationship_refresh(
            &mut commands,
            &mut network_refresh_state,
            pending.refresh_pending || network_refresh.unwrap_or(false),
            source.client_read(),
        );
    }
    let pending_after = emt_rx.len();
    if pending_after > 0 {
        redraw.write(bevy::window::RequestRedraw);
    }
    record_emit_drain_batch(&mut emit_drain_telemetry, pending_before, processed, pending_after);
}

#[cfg(test)]
mod tests {
    use crate::ui::player_state_cache::PlayerStateCache;
    use bevy::prelude::{App, On, ResMut, Resource};

    use super::*;

    // T2: source receipt, the original relationship query owner and its World
    // callback must cooperate; a reducer-only test cannot expose this CQ race.
    #[tokio::test]
    async fn network_notification_batch_source_invalidates_blocked_read_before_ui_consumes_dirty() {
        use bevy::ecs::system::RunSystemOnce;
        #[derive(Resource, Default)]
        struct Seen {
            tasks: Vec<AsyncTask>,
            snapshots: usize,
        }
        let (source, receive) = tokio::sync::mpsc::unbounded_channel();
        let (ingress, effects) =
            crate::playback_ingress::spawn(&tokio::runtime::Handle::current(), receive, Default::default());
        let (ivk_tx, _) = tokio::sync::mpsc::channel(1);
        let mut app = App::new();
        app.insert_resource(ingress)
            .insert_resource(crate::ResourceClientCtx {
                invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
                emt_rx: effects,
                rt: tokio::runtime::Handle::current(),
            })
            .init_resource::<Seen>()
            .add_plugins(EmitHandlerPlugin)
            .add_observer(|mut event: On<AsyncTask>, mut seen: ResMut<Seen>| seen.tasks.push(AsyncTask(event.0.take())))
            .add_observer(|_: On<NetworkRelationshipsRefreshed>, mut seen: ResMut<Seen>| seen.snapshots += 1);
        app.world_mut()
            .run_system_once(
                |mut commands: bevy::prelude::Commands,
                 mut state: ResMut<FrontendNetworkRefreshState>,
                 source: bevy::prelude::Res<DisplayInvalidation>| {
                    spawn_network_relationship_refresh(&mut commands, &mut state, false, source.client_read());
                },
            )
            .unwrap();
        app.world_mut().flush();
        let mut old = app.world_mut().resource_mut::<Seen>().tasks.pop().unwrap();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let old = tokio::spawn(old.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx }));
        let lianyin_share::structs::invoke::Ivk::GetDiscoveredClients(reply) = ivk_rx.recv().await.unwrap() else {
            panic!("original relationship owner must issue its snapshot query");
        };
        for _ in 0..200 {
            source.send(Emt::ClientExpired("peer".into())).unwrap();
        }
        source
            .send(Emt::Warning(lianyin_share::structs::emit::WarningMsg {
                i18n_key: "source-barrier".into(),
                args: Default::default(),
            }))
            .unwrap();
        // A FIFO effect proves all source invalidations were received. Do not
        // advance World: the old CQ must already have lost qualification.
        {
            let mut ctx = app.world_mut().resource_mut::<crate::ResourceClientCtx>();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !matches!(ctx.emt_rx.recv().await.unwrap(), Emt::Warning(_)) {}
            })
            .await
            .expect("source must deliver the FIFO barrier");
        }
        reply.send(Ok(Vec::new())).unwrap();
        old.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<Seen>().snapshots,
            0,
            "source invalidation must reject an old CQ before the UI consumes dirty"
        );
        app.update();
        assert_eq!(
            app.world().resource::<Seen>().tasks.len(),
            1,
            "the invalidated read must settle and leave exactly one current follow-up"
        );
        let mut current = app.world_mut().resource_mut::<Seen>().tasks.pop().unwrap();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let current = tokio::spawn(current.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx }));
        let lianyin_share::structs::invoke::Ivk::GetDiscoveredClients(reply) = ivk_rx.recv().await.unwrap() else {
            panic!("follow-up query");
        };
        reply.send(Err(anyhow::anyhow!("transient read failure"))).unwrap();
        current.await.unwrap().unwrap().apply(app.world_mut());
        app.update();
        app.update();
        assert!(
            app.world().resource::<Seen>().tasks.is_empty(),
            "a failed latest read settles without retrying its consumed hint"
        );
    }

    #[tokio::test]
    async fn network_notification_batch_source_retains_only_business_fifo_while_ui_is_suspended() {
        let (source, receive) = tokio::sync::mpsc::unbounded_channel();
        let (_ingress, mut effects) =
            crate::playback_ingress::spawn(&tokio::runtime::Handle::current(), receive, Default::default());
        for _ in 0..500 {
            source.send(Emt::ClientExpired("peer".into())).unwrap();
            source.send(Emt::DevicesChanged(())).unwrap();
        }
        for count in [1, 2, 3] {
            source
                .send(Emt::PendingRequestsChanged(
                    lianyin_share::structs::emit::PendingRequestsChangedMsg { count },
                ))
                .unwrap();
        }
        source
            .send(Emt::Warning(lianyin_share::structs::emit::WarningMsg {
                i18n_key: "source-barrier".into(),
                args: Default::default(),
            }))
            .unwrap();
        let mut events = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(event) = effects.recv().await {
                let done = matches!(&event, Emt::Warning(_));
                events.push(event);
                if done {
                    break;
                }
            }
        })
        .await
        .expect("source must deliver the FIFO barrier");
        assert_eq!(
            events.len(),
            4,
            "display history must not accumulate in the business FIFO while UI frames stop"
        );
        let counts: Vec<_> = events
            .into_iter()
            .filter_map(|event| match event {
                Emt::PendingRequestsChanged(message) => Some(message.count),
                _ => None,
            })
            .collect();
        assert_eq!(
            counts,
            [1, 2, 3],
            "original business results retain their delivery order"
        );
    }

    // T2/default: exercise the actual Emit drain and its AsyncTask boundary.
    // Keep every notification, but issue one relationship lookup for the batch.
    #[tokio::test]
    async fn network_notification_batch_keeps_events_and_issues_one_refresh() {
        #[derive(Resource, Default)]
        struct Observed {
            tasks: Vec<AsyncTask>,
            notifications: usize,
            pending_invalidations: Vec<bool>,
        }
        let (emit_tx, emit_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(1);
        let mut app = App::new();
        app.insert_resource(crate::ResourceClientCtx {
            invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
            emt_rx: emit_rx,
            rt: tokio::runtime::Handle::current(),
        })
        .init_resource::<PlayerStateCache>()
        .init_resource::<Observed>()
        .add_plugins(EmitHandlerPlugin)
        .add_observer(|mut event: On<AsyncTask>, mut seen: ResMut<Observed>| seen.tasks.push(AsyncTask(event.0.take())))
        .add_observer(|_: On<PendingRequestsChanged>, mut seen: ResMut<Observed>| seen.notifications += 1)
        .add_observer(|_: On<AccessResponseReceived>, mut seen: ResMut<Observed>| seen.notifications += 1)
        .add_observer(|event: On<NetworkRelationshipsRefreshed>, mut seen: ResMut<Observed>| {
            seen.pending_invalidations.push(event.refresh_pending)
        });
        emit_tx
            .send(Emt::AccessResponseReceived(
                lianyin_share::structs::emit::AccessResponseReceivedMsg {
                    request_id: uuid::Uuid::nil(),
                    responder_name: "Peer".into(),
                    accepted: true,
                },
            ))
            .unwrap();
        emit_tx
            .send(Emt::PendingRequestsChanged(
                lianyin_share::structs::emit::PendingRequestsChangedMsg { count: 1 },
            ))
            .unwrap();
        app.update();
        let seen = app.world().resource::<Observed>();
        assert_eq!(seen.notifications, 2);
        assert_eq!(seen.tasks.len(), 1);
        let mut task = app.world_mut().resource_mut::<Observed>().tasks.pop().unwrap();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let invocation = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
        let responder = async {
            match ivk_rx.recv().await.unwrap() {
                lianyin_share::structs::invoke::Ivk::GetDiscoveredClients(reply) => reply.send(Ok(vec![])).unwrap(),
                _ => panic!("relationship refresh must read the client snapshot"),
            }
            assert!(
                ivk_rx.recv().await.is_none(),
                "pending data must be read once by its mounted area"
            );
        };
        let (result, ()) = tokio::join!(invocation, responder);
        result.unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Observed>().pending_invalidations, vec![true]);
    }

    #[tokio::test]
    async fn emit_drain_yields_and_redraws_until_business_events_finish_in_order() {
        use bevy::{ecs::message::Messages, window::RequestRedraw};

        #[derive(Resource, Default)]
        struct Received(Vec<String>);

        let (emit_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(1);
        let mut app = App::new();
        app.insert_resource(ResourceClientCtx {
            invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
            emt_rx,
            rt: tokio::runtime::Handle::current(),
        })
        .init_resource::<PlayerStateCache>()
        .init_resource::<Received>()
        .add_plugins(EmitHandlerPlugin)
        .add_observer(|event: On<WarningEvent>, mut received: ResMut<Received>| {
            received.0.push(event.i18n_key.clone());
        });

        let keys: Vec<_> = (0..67).map(|index| format!("warning-{index}")).collect();
        for key in &keys {
            emit_tx
                .send(Emt::Warning(lianyin_share::structs::emit::WarningMsg {
                    i18n_key: key.clone(),
                    args: Default::default(),
                }))
                .unwrap();
        }
        for (end, pending) in [(32, true), (64, true), (67, false)] {
            app.update();
            assert_eq!(app.world().resource::<Received>().0, keys[..end]);
            let mut redraw = app.world_mut().resource_mut::<Messages<RequestRedraw>>();
            assert_eq!(!redraw.is_empty(), pending);
            redraw.clear();
        }
    }

    #[test]
    fn device_restore_refresh_resource_is_scoped() {
        let state = DeviceRestoreRefreshState::default();
        assert!(state.scopes.is_empty());
    }

    fn local_scope(id: &str) -> DeviceRestoreChangeScope {
        DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: id.to_string(),
        }
    }

    #[test]
    fn device_restore_event_only_invalidates_scope() {
        let mut state = DeviceRestoreRefreshState::default();
        let first = local_scope("speaker-a");
        let untouched = local_scope("speaker-b");

        assert_eq!(state.reserve(&first), Some(1));
        assert!(state.scopes.contains_key(&first));
        assert!(!state.scopes.contains_key(&untouched));
    }

    #[test]
    fn same_revision_auto_toggle_applies_only_latest_refresh_generation() {
        let mut state = DeviceRestoreRefreshState::default();
        let scope = local_scope("speaker-a");
        let first = state.begin_mutation(&scope).expect("off generation");
        let second = state.begin_mutation(&scope).expect("on generation");

        assert!(!state.should_apply_final_snapshot(&scope, first, Some(7)));
        assert!(state.should_apply_final_snapshot(&scope, second, Some(7)));
    }

    #[test]
    fn backend_emit_during_mutation_reserves_a_new_generation() {
        let mut state = DeviceRestoreRefreshState::default();
        let scope = local_scope("speaker-a");
        let mutation = state.begin_mutation(&scope).expect("mutation generation");
        let emitted = state.reserve_event(&scope).expect("emit generation");

        assert!(emitted > mutation);
        assert!(!state.should_apply_final_snapshot(&scope, mutation, Some(7)));
        assert!(state.should_apply_final_snapshot(&scope, emitted, Some(7)));
    }

    #[test]
    fn late_emit_from_old_mutation_follows_its_arrival_generation() {
        let mut state = DeviceRestoreRefreshState::default();
        let scope = local_scope("speaker-a");
        let old_mutation = state.begin_mutation(&scope).expect("old mutation");
        let current_mutation = state.begin_mutation(&scope).expect("current mutation");
        assert!(!state.finish_mutation(&scope, old_mutation));
        assert!(state.finish_mutation(&scope, current_mutation));
        let outcome = state.reserve(&scope).expect("outcome refresh");
        let late_emit = state.reserve_event(&scope).expect("late emit refresh");

        assert!(!state.should_apply_final_snapshot(&scope, outcome, Some(7)));
        assert!(state.should_apply_final_snapshot(&scope, late_emit, Some(7)));
    }

    #[test]
    fn same_revision_emit_and_success_outcome_follow_arrival_generation() {
        let scope = local_scope("speaker-a");

        let mut emit_then_outcome = DeviceRestoreRefreshState::default();
        let mutation = emit_then_outcome.begin_mutation(&scope).expect("mutation");
        let emitted = emit_then_outcome.reserve_event(&scope).expect("emit");
        assert!(emit_then_outcome.finish_mutation(&scope, mutation));
        let outcome = emit_then_outcome.reserve(&scope).expect("outcome");
        assert!(!emit_then_outcome.should_apply_final_snapshot(&scope, emitted, Some(7)));
        assert!(emit_then_outcome.should_apply_final_snapshot(&scope, outcome, Some(7)));

        let mut outcome_then_emit = DeviceRestoreRefreshState::default();
        let mutation = outcome_then_emit.begin_mutation(&scope).expect("mutation");
        assert!(outcome_then_emit.finish_mutation(&scope, mutation));
        let outcome = outcome_then_emit.reserve(&scope).expect("outcome");
        let emitted = outcome_then_emit.reserve_event(&scope).expect("emit");
        assert!(!outcome_then_emit.should_apply_final_snapshot(&scope, outcome, Some(7)));
        assert!(outcome_then_emit.should_apply_final_snapshot(&scope, emitted, Some(7)));
    }

    #[test]
    fn generation_overflow_clears_scope_mutation_and_retry_state() {
        let mut state = DeviceRestoreRefreshState::default();
        let scope = local_scope("speaker-a");
        let mutation = state.begin_mutation(&scope).expect("mutation");
        assert!(state.mark_force_revoke_retryable(&scope, mutation));
        state.scopes.get_mut(&scope).expect("scope").refresh_generation = u64::MAX;

        assert_eq!(state.reserve_event(&scope), None);
        assert!(!state.scopes.contains_key(&scope));
        assert!(!state.mutation_generations.contains_key(&scope));
        assert!(!state.force_revoke_retryable("speaker-a"));
    }

    #[test]
    fn late_authority_result_cannot_replace_newer_revision() {
        let mut state = DeviceRestoreRefreshState::default();
        let scope = local_scope("speaker-a");
        let first = state.reserve(&scope).expect("first generation");
        assert!(state.should_apply_final_snapshot(&scope, first, Some(9)));

        let second = state.reserve(&scope).expect("second generation");
        assert!(!state.should_apply_final_snapshot(&scope, second, Some(8)));
        assert!(state.should_apply_final_snapshot(&scope, second, Some(9)));
    }

    #[test]
    fn retryable_force_revoke_is_visible_only_for_current_mutation_generation() {
        let mut state = DeviceRestoreRefreshState::default();
        let scope = local_scope("speaker-a");
        let stale = state.begin_mutation(&scope).expect("first generation");
        let current = state.begin_mutation(&scope).expect("second generation");

        assert!(!state.mark_force_revoke_retryable(&scope, stale));
        assert!(!state.force_revoke_retryable("speaker-a"));
        assert!(state.mark_force_revoke_retryable(&scope, current));
        assert!(state.force_revoke_retryable("speaker-a"));
        assert!(state.clear_force_revoke_retryable(&scope, current));
        assert!(!state.force_revoke_retryable("speaker-a"));
    }

    #[test]
    fn terminal_toast_is_deduplicated_by_device_and_revision() {
        let mut state = DeviceRestoreRefreshState::default();

        assert!(state.should_show_terminal_toast("speaker-a", 9));
        assert!(!state.should_show_terminal_toast("speaker-a", 9));
        assert!(state.should_show_terminal_toast("speaker-a", 10));
        assert!(state.should_show_terminal_toast("speaker-b", 9));
    }

    #[test]
    fn network_refresh_generation_only_allows_latest_result() {
        let mut state = FrontendNetworkRefreshState::default();

        let first = reserve_network_refresh_generation(&mut state);
        let second = reserve_network_refresh_generation(&mut state);

        assert!(!should_apply_network_refresh_result(&mut state, first));
        assert!(should_apply_network_refresh_result(&mut state, second));
        assert_eq!(state.latest_applied_generation, second);
    }

    #[test]
    fn network_refresh_snapshot_skips_failed_discovery() {
        let snapshot = build_network_relationship_refresh_snapshot(Err(anyhow::anyhow!("boom")), false);

        assert!(snapshot.is_none());
    }

    #[test]
    fn network_refresh_snapshot_preserves_pending_invalidation() {
        let snapshot = build_network_relationship_refresh_snapshot(Ok(vec![]), true)
            .expect("successful client lookup produces a snapshot");

        assert!(snapshot.clients.is_empty());
        assert!(snapshot.refresh_pending);
    }
}
