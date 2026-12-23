//! Independent source and transport settings share the same request and feedback path.
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::ValueChange,
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    invoke::{
        GetZoneSyncSnapshotInvoke, InvokeSenderTrait, SetZonePreferenceInvoke, SetZonePreferenceOutcome,
        SetZonePreferenceRejectReason,
    },
    player_state::{ZoneId, ZonePreference, ZoneSourcePreference, ZoneSyncSnapshot, ZoneTransportPreference},
};
use std::collections::HashMap;
use uuid::Uuid;

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::player_state_cache::PlayerStateCache,
};

pub(super) async fn save_zone_preference(
    ivk: &impl InvokeSenderTrait,
    zone_id: ZoneId,
    preference: ZonePreference,
) -> anyhow::Result<SetZonePreferenceOutcome> {
    let authority = ivk.get_control_authority_snapshot().await?;
    ivk.set_zone_preference(SetZonePreferenceInvoke {
        control_authority_revision: authority.snapshot.control_authority_revision,
        zone_id,
        preference,
    })
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Feedback {
    SavedIncomplete,
    Rejected(SetZonePreferenceRejectReason),
    RequestFailed,
    RefreshFailed,
}

enum Request {
    Pending { id: Uuid, preference: ZonePreference },
    Feedback(Feedback),
}

#[derive(Resource, Default)]
pub(in crate::ui::view::settings) struct ZonePreferenceRequests(HashMap<Setting, Request>);

#[derive(PartialEq, Eq, Hash, Clone)]
struct Setting {
    zone: ZoneId,
    field: PreferenceField,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PreferenceField {
    Source,
    Transport,
}

impl PreferenceField {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Source => "settings-audio-zone-source",
            Self::Transport => "settings-audio-zone-transport",
        }
    }

    fn choices(self) -> &'static [ZonePreference] {
        use ZonePreference::{Source, Transport};
        match self {
            Self::Source => &[
                Source(ZoneSourcePreference::HostLocalFirst),
                Source(ZoneSourcePreference::QualityFirst),
            ],
            Self::Transport => &[
                Transport(ZoneTransportPreference::Raw),
                Transport(ZoneTransportPreference::Pcm),
                Transport(ZoneTransportPreference::Opus),
            ],
        }
    }

    pub(crate) fn read(self, snapshot: &ZoneSyncSnapshot) -> ZonePreference {
        match self {
            Self::Source => ZonePreference::Source(snapshot.source_preference),
            Self::Transport => ZonePreference::Transport(snapshot.transport_preference),
        }
    }
}

#[derive(Component)]
pub(in crate::ui::view::settings) struct PreferencePane {
    key: Setting,
    fallback: Option<ZonePreference>,
    read_only: bool,
    remote: bool,
}

#[derive(Component)]
pub(in crate::ui::view::settings) struct PreferenceGroup(Entity);
#[derive(Component)]
pub(in crate::ui::view::settings) struct Choice {
    pane: Entity,
    preference: ZonePreference,
}
#[derive(Component)]
pub(in crate::ui::view::settings) struct Status(Entity);

#[derive(Component)]
pub(in crate::ui::view::settings) struct ProfileText(Entity, Option<usize>, Option<&'static str>);

#[derive(Component)]
pub(in crate::ui::view::settings) struct ProfileBar(Entity, usize, u8);

fn profile(preference: ZoneTransportPreference) -> (&'static str, [(u8, u8); 3]) {
    match preference {
        ZoneTransportPreference::Raw => ("settings-audio-transport-note-raw", [(2, 3), (1, 1), (1, 2)]),
        ZoneTransportPreference::Pcm => ("settings-audio-transport-note-pcm", [(3, 3), (2, 2), (2, 2)]),
        ZoneTransportPreference::Opus => ("settings-audio-transport-note-opus", [(1, 1), (2, 3), (2, 3)]),
    }
}

fn cost_key(range: (u8, u8)) -> &'static str {
    match range {
        (1, 1) => "settings-audio-transport-low",
        (1, 2) => "settings-audio-transport-low-medium",
        (2, 2) => "settings-audio-transport-medium",
        (2, 3) => "settings-audio-transport-medium-high",
        _ => "settings-audio-transport-high",
    }
}

fn spawn_profile(rows: &mut RelatedSpawner<ChildOf>, i18n: &I18n) {
    let pane = rows.target_entity();
    rows.spawn((
        ProfileText(pane, None, None),
        Text::default(),
        ClassList::new("zone-mode-note"),
    ));
    rows.spawn((
        Text::new(i18n.t("settings-audio-transport-costs")),
        ClassList::new("zone-mode-cost-heading"),
    ));
    let costs = rows.spawn((Node::default(), ClassList::new("zone-mode-costs"))).id();
    let world = rows.world_mut();
    for (index, key) in [
        "settings-audio-transport-network",
        "settings-audio-transport-compute",
        "settings-audio-transport-power",
    ]
    .into_iter()
    .enumerate()
    {
        let metric = world
            .spawn((Node::default(), ClassList::new("zone-mode-metric"), ChildOf(costs)))
            .id();
        world.spawn((
            Text::new(i18n.t(key)),
            ClassList::new("zone-detail-muted"),
            ChildOf(metric),
        ));
        world.spawn((
            ProfileText(pane, Some(index), None),
            Text::default(),
            ClassList::new("zone-mode-cost-value"),
            ChildOf(metric),
        ));
        let scale = world
            .spawn((Node::default(), ClassList::new("zone-mode-scale"), ChildOf(metric)))
            .id();
        for level in 1..=3 {
            world.spawn((
                Node::default(),
                ProfileBar(pane, index, level),
                ClassList::new("zone-mode-step"),
                ChildOf(scale),
            ));
        }
    }
}

fn label(i18n: &I18n, preference: ZonePreference) -> String {
    use ZonePreference::{Source, Transport};
    match preference {
        Source(ZoneSourcePreference::HostLocalFirst) => i18n.t("settings-audio-zone-source-local"),
        Source(ZoneSourcePreference::QualityFirst) => i18n.t("settings-audio-zone-source-quality"),
        Transport(ZoneTransportPreference::Raw) => i18n.t("settings-audio-zone-transport-raw"),
        Transport(ZoneTransportPreference::Pcm) => "PCM".into(),
        Transport(ZoneTransportPreference::Opus) => "Opus".into(),
    }
}

pub(crate) fn zone_preference_pane(zone_id: ZoneId, field: PreferenceField, i18n: I18n) -> impl Bundle {
    (
        PreferencePane {
            key: Setting { zone: zone_id, field },
            fallback: None,
            read_only: false,
            remote: false,
        },
        Node::default(),
        ClassList::new("zone-mode-pane"),
        Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
            let pane = rows.target_entity();
            use ui_widget::design_system as ds;
            let icons = rows
                .world_mut()
                .get_resource::<ResSvgIcons>()
                .map(|icons| icons.icons.clone());
            let group = match rows.world_mut().spawn_scene(ds::segmented(i18n.t(field.title()), ())) {
                Ok(mut group) => group
                    .insert((ChildOf(pane), PreferenceGroup(pane)))
                    .observe(on_choice)
                    .id(),
                Err(error) => {
                    error!(?error, "could not mount Zone preference group");
                    return;
                }
            };
            for &preference in field.choices() {
                let label = label(&i18n, preference);
                let mark = icons.as_ref().map(|icons| {
                    let icon = icons.check();
                    bsn! { @ds::svg_icon(icon) ClassList::new("zone-mode-check") }
                });
                match rows
                    .world_mut()
                    .spawn_scene(ds::segmented_item(label.clone(), bsn_list! {{mark} -- Text(label)}))
                {
                    Ok(mut button) => {
                        button.insert((ChildOf(group), Choice { pane, preference }));
                    }
                    Err(error) => error!(?error, "could not mount Zone preference choice"),
                }
            }
            if field == PreferenceField::Transport {
                spawn_profile(rows, &i18n);
            }
            rows.spawn((
                Status(pane),
                Text::default(),
                Node {
                    display: Display::None,
                    ..default()
                },
                bevy_flair::prelude::ClassList::new("zone-detail-warning"),
            ));
        })),
    )
}

pub(crate) fn sync_preference_view(
    world: &mut World,
    parent: Entity,
    fallback: Option<ZonePreference>,
    read_only: bool,
    remote: bool,
) {
    let Some(entity) = world.get::<Children>(parent).and_then(|children| {
        children
            .iter()
            .find(|&child| world.get::<PreferencePane>(child).is_some())
    }) else {
        return;
    };
    let mut pane = world.get_mut::<PreferencePane>(entity).unwrap();
    if (pane.read_only, pane.remote, pane.fallback) != (read_only, remote, fallback) {
        pane.read_only = read_only;
        pane.remote = remote;
        pane.fallback = fallback;
    }
}

impl PreferencePane {
    fn disabled(&self, requests: &ZonePreferenceRequests) -> bool {
        self.read_only || self.remote || matches!(requests.0.get(&self.key), Some(Request::Pending { .. }))
    }

    fn selected(&self, cache: Option<&PlayerStateCache>) -> Option<ZonePreference> {
        if !self.remote
            && let Some(snapshot) = cache.and_then(|cache| cache.zone_sync_snapshot(&self.key.zone))
        {
            return Some(self.key.field.read(snapshot));
        }
        self.fallback
    }
}

fn on_choice(
    event: On<ValueChange<Entity>>,
    choices: Query<&Choice>,
    cache: Option<Res<PlayerStateCache>>,
    panes: Query<&PreferencePane>,
    mut requests: ResMut<ZonePreferenceRequests>,
    mut commands: Commands,
) {
    let Ok(choice) = choices.get(event.value) else { return };
    let Ok(pane) = panes.get(choice.pane) else { return };
    let preference = choice.preference;
    if pane.disabled(&requests) || pane.selected(cache.as_deref()) == Some(preference) {
        return;
    }
    let key = pane.key.clone();
    let zone_id = key.zone.clone();
    let id = Uuid::now_v7();
    requests.0.insert(key.clone(), Request::Pending { id, preference });
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let outcome = save_zone_preference(&ivk, zone_id.clone(), preference).await;
        let (feedback, mut snapshot) = match outcome {
            Ok(SetZonePreferenceOutcome::Accepted { snapshot, issues }) => (
                (!issues.is_empty()).then_some(Feedback::SavedIncomplete),
                Some(snapshot),
            ),
            Ok(SetZonePreferenceOutcome::Rejected { reason }) => (Some(Feedback::Rejected(reason)), None),
            Err(error) => {
                tracing::warn!(zone_id, %error, "Zone preference request failed");
                (Some(Feedback::RequestFailed), None)
            }
        };
        if snapshot.is_none() {
            snapshot = ivk
                .get_zone_sync_snapshot(GetZoneSyncSnapshotInvoke {
                    zone_id: zone_id.clone(),
                })
                .await
                .ok();
        }
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| complete_request(world, &key, id, feedback, snapshot));
        Ok(queue)
    }));
}

fn complete_request(
    world: &mut World,
    key: &Setting,
    id: Uuid,
    feedback: Option<Feedback>,
    snapshot: Option<ZoneSyncSnapshot>,
) {
    let mut requests = world.resource_mut::<ZonePreferenceRequests>();
    if !matches!(requests.0.get(key), Some(Request::Pending { id: current, .. }) if *current == id) {
        return;
    }
    let snapshot = snapshot.filter(|s| s.zone_id == key.zone);
    match feedback.or_else(|| snapshot.is_none().then_some(Feedback::RefreshFailed)) {
        Some(feedback) => {
            requests.0.insert(key.clone(), Request::Feedback(feedback));
        }
        None => {
            requests.0.remove(key);
        }
    }
    if let Some(snapshot) = snapshot {
        let mut cache = world.resource_mut::<PlayerStateCache>();
        cache.apply_zone_sync_snapshot(&snapshot);
    }
}

fn feedback_key(feedback: Feedback) -> &'static str {
    match feedback {
        Feedback::SavedIncomplete => "settings-audio-zone-transport-saved-incomplete",
        Feedback::Rejected(SetZonePreferenceRejectReason::StaleRevision) => "settings-audio-zone-transport-stale",
        Feedback::RequestFailed => "settings-audio-zone-transport-failed",
        Feedback::RefreshFailed => "settings-audio-zone-transport-refresh-failed",
    }
}

pub(in crate::ui::view::settings) fn sync_preference_panes(
    mut commands: Commands,
    requests: Res<ZonePreferenceRequests>,
    cache: Option<Res<PlayerStateCache>>,
    i18n: Res<I18n>,
    panes: Query<&PreferencePane>,
    changed_panes: Query<(), Changed<PreferencePane>>,
    groups: Query<(Entity, &PreferenceGroup, Has<InteractionDisabled>)>,
    buttons: Query<(Entity, &Choice, Has<Checked>, Has<InteractionDisabled>)>,
    mut statuses: Query<(&Status, &mut Text, &mut Node, &mut ClassList)>,
    mut profile_texts: Query<(&mut ProfileText, &mut Text), Without<Status>>,
    mut bars: Query<(&ProfileBar, &mut ClassList), Without<Status>>,
) {
    if panes.is_empty()
        || (!requests.is_changed()
            && !i18n.is_changed()
            && !cache.as_ref().is_some_and(|cache| cache.is_changed())
            && changed_panes.is_empty())
    {
        return;
    }
    for (entity, group, disabled) in &groups {
        if let Ok(pane) = panes.get(group.0)
            && disabled != pane.disabled(&requests)
        {
            if !disabled {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
    let selection = |pane: &PreferencePane| {
        if !pane.remote
            && !pane.read_only
            && let Some(Request::Pending { preference, .. }) = requests.0.get(&pane.key)
        {
            Some(*preference)
        } else {
            pane.selected(cache.as_deref())
        }
    };
    let transport = |pane: &PreferencePane| match selection(pane) {
        Some(ZonePreference::Transport(mode)) => Some(mode),
        _ => None,
    };
    for (entity, choice, checked, disabled) in &buttons {
        let Ok(pane) = panes.get(choice.pane) else { continue };
        let selected = selection(pane) == Some(choice.preference);
        let mut button = commands.entity(entity);
        if checked != selected {
            if selected {
                button.insert(Checked);
            } else {
                button.remove::<Checked>();
            }
        }
        if disabled != pane.disabled(&requests) {
            if !disabled {
                button.insert(InteractionDisabled);
            } else {
                button.remove::<InteractionDisabled>();
            }
        }
    }
    for (mut field, mut text) in &mut profile_texts {
        let next = panes.get(field.0).ok().and_then(&transport).map(|mode| {
            let (note, ranges) = profile(mode);
            field.1.map_or(note, |index| cost_key(ranges[index]))
        });
        if field.2 != next || i18n.is_changed() {
            if field.2 != next {
                field.2 = next;
            }
            let label = next.map_or_else(String::new, |key| i18n.t(key));
            if text.0 != label {
                text.0 = label;
            }
        }
    }
    for (bar, mut classes) in &mut bars {
        let (min, max) = panes
            .get(bar.0)
            .ok()
            .and_then(&transport)
            .map_or((0, 0), |mode| profile(mode).1[bar.1]);
        for (class, active) in [("is-solid", bar.2 <= min), ("is-range", bar.2 > min && bar.2 <= max)] {
            if active && !classes.contains(class) {
                classes.add(class);
            } else if !active && classes.contains(class) {
                classes.remove(class);
            }
        }
    }
    for (status, mut text, mut node, mut classes) in &mut statuses {
        let Ok(pane) = panes.get(status.0) else { continue };
        let label = match requests.0.get(&pane.key) {
            Some(Request::Pending { .. }) if !pane.remote && !pane.read_only => {
                if !classes.contains("zone-detail-status") {
                    *classes = ClassList::new("zone-detail-status");
                }
                i18n.t(match pane.key.field {
                    PreferenceField::Source => "settings-audio-zone-source-pending",
                    PreferenceField::Transport => "settings-audio-zone-transport-pending",
                })
            }
            Some(Request::Feedback(feedback)) if !pane.remote => {
                if !classes.contains("zone-detail-warning") {
                    *classes = ClassList::new("zone-detail-warning");
                }
                i18n.t(feedback_key(*feedback))
            }
            _ => String::new(),
        };
        let display = if label.is_empty() { Display::None } else { Display::Flex };
        if node.display != display {
            node.display = display;
        }
        if text.0 != label {
            text.0 = label;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;

    // T2: drive real ValueChange and AsyncTask observers with the projected
    // controls. No renderer, devices or backend connection are involved.
    #[test]
    fn zone_selection_preferences_keep_independent_pending_and_read_only_state() {
        #[derive(Resource, Default)]
        struct Tasks(usize);
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            bevy::asset::AssetPlugin::default(),
            bevy::scene::ScenePlugin,
        ))
        .init_resource::<ZonePreferenceRequests>()
        .init_resource::<PlayerStateCache>()
        .init_resource::<Tasks>()
        .add_observer(|_: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0 += 1);
        let world = app.world_mut();
        let i18n = crate::i18n::build_i18n("en");
        world.insert_resource(i18n.clone());
        let snapshot = ZoneSyncSnapshot {
            zone_id: "room".into(),
            ..Default::default()
        };
        let transport = Setting {
            zone: snapshot.zone_id.clone(),
            field: PreferenceField::Transport,
        };
        let source = Setting {
            zone: snapshot.zone_id.clone(),
            field: PreferenceField::Source,
        };
        world
            .resource_mut::<PlayerStateCache>()
            .apply_zone_sync_snapshot(&snapshot);

        let pane = world
            .spawn(zone_preference_pane(
                snapshot.zone_id.clone(),
                PreferenceField::Transport,
                i18n.clone(),
            ))
            .id();
        let source_pane = world
            .spawn(zone_preference_pane(
                snapshot.zone_id.clone(),
                PreferenceField::Source,
                i18n,
            ))
            .id();
        let button = |world: &mut World, pref| {
            world
                .query::<(Entity, &Choice)>()
                .iter(world)
                .find_map(|(entity, choice)| (choice.preference == pref).then_some(entity))
                .unwrap()
        };
        let opus = button(world, ZonePreference::Transport(ZoneTransportPreference::Opus));
        let pcm = button(world, ZonePreference::Transport(ZoneTransportPreference::Pcm));
        let quality = button(world, ZonePreference::Source(ZoneSourcePreference::QualityFirst));
        let local = button(world, ZonePreference::Source(ZoneSourcePreference::HostLocalFirst));
        let choose = |world: &mut World, value| {
            let group = world.get::<ChildOf>(value).unwrap().parent();
            world.trigger(ValueChange {
                source: group,
                value,
                is_final: true,
            });
            world.flush();
        };
        choose(world, opus);
        let first = match &world.resource::<ZonePreferenceRequests>().0[&transport] {
            Request::Pending { id, .. } => *id,
            _ => panic!("pending choice"),
        };
        world.run_system_once(sync_preference_panes).unwrap();
        let group = world.get::<ChildOf>(opus).unwrap().parent();
        assert!(world.get::<InteractionDisabled>(group).is_some());
        assert!(world.get::<InteractionDisabled>(pcm).is_some());
        assert!(world.get::<InteractionDisabled>(quality).is_none());
        assert!(
            world
                .query::<(&Status, &Text, &Node)>()
                .iter(world)
                .any(|(status, text, node)| status.0 == pane && !text.0.is_empty() && node.display == Display::Flex)
        );
        choose(world, opus);
        choose(world, pcm);
        choose(world, quality);
        assert_eq!(world.resource::<Tasks>().0, 2);
        let quality_request = match &world.resource::<ZonePreferenceRequests>().0[&source] {
            Request::Pending { id, .. } => *id,
            _ => panic!("missing source request"),
        };
        complete_request(world, &transport, first, Some(Feedback::RequestFailed), None);
        world.run_system_once(sync_preference_panes).unwrap();
        assert!(world.get::<InteractionDisabled>(group).is_none());
        assert!(world.get::<InteractionDisabled>(pcm).is_none());
        assert!(world.get::<Checked>(opus).is_none());
        assert!(world.get::<InteractionDisabled>(quality).is_some());
        choose(world, pcm);
        complete_request(world, &transport, first, Some(Feedback::RequestFailed), None);
        let latest = match &world.resource::<ZonePreferenceRequests>().0[&transport] {
            Request::Pending {
                id,
                preference: ZonePreference::Transport(ZoneTransportPreference::Pcm),
            } => *id,
            _ => panic!("new choice lost"),
        };
        complete_request(
            world,
            &transport,
            latest,
            None,
            Some(ZoneSyncSnapshot {
                snapshot_version: 2,
                transport_preference: ZoneTransportPreference::Pcm,
                source_preference: Default::default(),
                ..snapshot
            }),
        );
        world.run_system_once(sync_preference_panes).unwrap();
        assert!(world.get::<Checked>(pcm).is_some());
        assert!(world.get::<Checked>(opus).is_none());
        assert!(world.get::<Checked>(quality).is_some());
        complete_request(world, &source, quality_request, Some(Feedback::RequestFailed), None);
        world.run_system_once(sync_preference_panes).unwrap();
        assert!(world.get::<Checked>(local).is_some());
        assert!(world.get::<Checked>(pcm).is_some());
        world.get_mut::<PreferencePane>(source_pane).unwrap().remote = true;
        choose(world, quality);
        world.get_mut::<PreferencePane>(pane).unwrap().read_only = true;
        choose(world, opus);
        assert_eq!(world.resource::<Tasks>().0, 3);
    }
}
