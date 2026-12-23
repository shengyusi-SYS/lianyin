//! Saved and shared audio sources inside the music library.
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use bevy::{
    a11y::AccessibilityNode,
    ecs::world::CommandQueue,
    input_focus::AutoFocus,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{RequestClose, observe},
};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use lianyin_share::{
    EndpointId,
    structs::{
        audio_input::{AudioSource, AudioSourceKind, AudioSourceLocation, PublishedAudioSource},
        invoke::{
            AudioSourceSelection, DeleteAudioSourceInvoke, InvokeSenderTrait, ListPeerAudioSourcesInvoke,
            PlayAudioSourceQueueInvoke, SaveAudioSourceInvoke, SetAudioSourcePublishedInvoke,
        },
        music::MusicMeta,
        permission::Permissions,
    },
};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{TapActivate, TextInputProps, TextInputValue, ThemeTextColor, tokens};

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::{
        playback_projection::selection_feedback::{selection_result, selection_task},
        player_state_cache::PlayerStateCache,
        popup::PopupLayer,
        ui_event::{AudioSourcesChangedEvent, NetworkRelationshipsRefreshed, WarningEvent},
        widget::external_library_dialog::mount_source_dialog,
    },
};

#[expect(dead_code, reason = "本机捕获设置入口暂未开放，保留捕获配置和弹窗测试")]
pub(crate) mod capture;

use super::library::shared_status::{self, ReadStatus};

pub struct ResourcesPlugin;

impl Plugin for ResourcesPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SharedRadioCatalog>()
            .add_systems(
                Update,
                (sync_source_play_buttons, sync_playback_notices, sync_save_buttons),
            )
            .add_observer(on_devices)
            .add_observer(on_sources)
            .add_observer(on_play)
            .add_observer(capture::changed);
    }
}

#[derive(Resource, Default)]
pub(super) struct SharedRadioCatalog {
    pub(super) peers: HashMap<EndpointId, SharedRadioPeer>,
    sequence: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct SharedRadioPeer {
    pub(super) name: String,
    pub(super) online: bool,
    pub(super) sources: Vec<PublishedAudioSource>,
    request: Option<u64>,
    pub(super) failed: bool,
}

#[derive(Component)]
struct LiveLibrary {
    saved: Entity,
    revision: u64,
    dirty: bool,
}

#[derive(Component)]
struct SourcePlayButton {
    peer: Option<EndpointId>,
}

#[derive(Component, Clone, PartialEq, Eq)]
enum SourceRow {
    Saved(AudioSource),
    Shared(EndpointId, PublishedAudioSource),
}

impl SourceRow {
    fn key(&self) -> (Option<EndpointId>, uuid::Uuid) {
        match self {
            Self::Saved(source) => (None, source.id),
            Self::Shared(peer, source) => (Some(*peer), source.id),
        }
    }
}

#[derive(Component)]
struct SourceListMessage(&'static str, ReadStatus);

#[derive(Component)]
struct SourcePlaybackNotice(Option<EndpointId>);

#[derive(Event)]
struct Play {
    source: AudioSourceSelection,
    title: String,
}

fn on_play(
    event: On<Play>,
    mut commands: Commands,
    cache: Res<PlayerStateCache>,
    catalog: Res<SharedRadioCatalog>,
    i18n: Res<I18n>,
) {
    let Some(guard) =
        crate::ui::playback_projection::selection_feedback::selection_guard(&mut commands, Some(&cache), None)
    else {
        return;
    };
    // A retained row can outlive the name shown when it was mounted.
    let queue_name = match &event.source {
        AudioSourceSelection::Saved {
            endpoint_id: Some(id), ..
        } => {
            let Some(peer) = catalog.peers.get(id) else { return };
            peer.name.clone()
        }
        _ => i18n.t("library-tab-live"),
    };
    let request = PlayAudioSourceQueueInvoke {
        guard: guard.clone(),
        source: event.source.clone(),
        queue_name,
    };
    let music = Some(MusicMeta {
        title: event.title.clone(),
        ..default()
    });
    let zone_id = guard.target.zone_id.clone();
    let task = selection_task(&mut commands, guard, music, move |sender| async move {
        Ok(selection_result(
            sender.play_audio_source_queue(request).await,
            "play_audio_source",
            Some(zone_id),
        ))
    });
    commands.trigger(task);
}

fn column(gap: f32) -> Node {
    Node {
        width: percent(100),
        flex_direction: FlexDirection::Column,
        row_gap: px(gap),
        ..default()
    }
}

fn header() -> Node {
    Node {
        justify_content: JustifyContent::SpaceBetween,
        align_items: AlignItems::Center,
        flex_wrap: FlexWrap::Wrap,
        column_gap: px(8),
        row_gap: px(8),
        ..default()
    }
}

fn heading(title: String) -> impl Bundle {
    (
        Text::new(title),
        Node::default(),
        ClassList::new("ordinary-library-section-title ordinary-radio-section-title"),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

pub(super) fn mount_live(world: &mut World, viewport: Entity) {
    let i18n = world.resource::<I18n>().clone();
    let owner = world
        .spawn((ChildOf(viewport), Name::new("library-live"), column(16.0)))
        .id();
    spawn_playback_notice(world, owner, None);
    world.spawn((ChildOf(owner), heading(i18n.t("resources-saved"))));
    let saved = world
        .spawn((
            ChildOf(owner),
            Name::new("library-live-saved"),
            ClassList::new("ordinary-library-rows"),
            column(4.0),
        ))
        .id();
    world.entity_mut(owner).insert(LiveLibrary {
        saved,
        revision: 0,
        dirty: false,
    });
    read_saved_live(world, owner, true);
}

pub(super) fn sync_live_location(world: &mut World, viewport: Entity, reentered: bool) {
    let Some(owner) = world
        .get::<Children>(viewport)
        .and_then(|children| children.iter().find(|&child| world.get::<LiveLibrary>(child).is_some()))
    else {
        return;
    };
    if world.get::<LiveLibrary>(owner).is_some_and(|live| live.dirty) {
        read_saved_live(world, owner, reentered);
    }
}

pub(super) fn live_add_button(i18n: &I18n, plus: bevy_resvg::prelude::UiSvg) -> impl Bundle + use<> {
    (
        ds::labelled_button(i18n.t("resources-save-source"), ButtonKind::Primary, Some(plus)),
        observe(|event: On<TapActivate>, mut commands: Commands| {
            let opener = event.entity;
            commands.queue(move |world: &mut World| open_editor(world, opener, EditAction::Save(None)));
        }),
    )
}

fn on_sources(_: On<AudioSourcesChangedEvent>, live: Query<Entity, With<LiveLibrary>>, mut commands: Commands) {
    for owner in &live {
        commands.queue(move |world: &mut World| read_saved_live(world, owner, false));
    }
}

fn on_devices(event: On<NetworkRelationshipsRefreshed>, mut commands: Commands) {
    let read = event.read.clone();
    let clients = event.clients.clone();
    commands.queue(move |world: &mut World| {
        if !read.is_current() {
            return;
        }
        let refresh = SharedRadioCatalog::update_peers(world.resource_mut(), &clients);
        if super::library::showing_sharing(world) {
            for peer in refresh {
                request_shared_radio(world, peer);
            }
        }
    });
}

impl SharedRadioCatalog {
    pub(super) fn directory_read_state(&self) -> (bool, bool) {
        (
            self.peers.values().any(|peer| peer.request.is_some()),
            self.peers
                .values()
                .any(|peer| peer.online && peer.failed && peer.request.is_none()),
        )
    }

    fn update_peers(
        mut catalog: Mut<Self>,
        clients: &[lianyin_share::structs::invoke::DiscoveredClientInfo],
    ) -> Vec<EndpointId> {
        let mut seen = HashSet::new();
        let mut refresh = Vec::new();
        for info in clients.iter().filter(|info| has_audio_sources(info)) {
            let Ok(id) = info.endpoint_id.parse::<EndpointId>() else {
                continue;
            };
            seen.insert(id);
            let name = [info.nickname.as_str(), info.display_name.as_str()]
                .into_iter()
                .find(|name| !name.is_empty())
                .map(Cow::Borrowed)
                .unwrap_or_else(|| Cow::Owned(id.fmt_short().to_string()));
            // Borrow immutably until a visible field actually changes.
            if catalog
                .peers
                .get(&id)
                .is_some_and(|peer| peer.online == info.is_reachable && peer.name.as_str() == name.as_ref())
            {
                continue;
            }
            let peer = catalog.peers.entry(id).or_default();
            peer.name = name.into_owned();
            if peer.online != info.is_reachable {
                peer.online = info.is_reachable;
                peer.request = None;
                if peer.online {
                    refresh.push(id);
                }
            }
        }
        if catalog.peers.len() != seen.len() {
            catalog.peers.retain(|id, _| seen.contains(id));
        }
        refresh
    }

    fn complete(&mut self, id: EndpointId, sequence: u64, result: anyhow::Result<Vec<PublishedAudioSource>>) {
        let Some(peer) = self.peers.get_mut(&id).filter(|peer| peer.request == Some(sequence)) else {
            return;
        };
        peer.request = None;
        peer.failed = result.is_err();
        if let Ok(mut sources) = result {
            sources.retain(|source| source.kind == AudioSourceKind::Network);
            peer.sources = sources;
        }
    }
}

fn has_audio_sources(info: &lianyin_share::structs::invoke::DiscoveredClientInfo) -> bool {
    use lianyin_share::structs::identity::PeerRelationViewKind;
    let facts = &info.relationship_view.facts;
    facts
        .effective_remote_permissions
        .is_some_and(|p| p.contains(Permissions::AUDIO_SOURCE_READ))
        && facts.kinds.iter().any(|kind| {
            matches!(
                kind,
                PeerRelationViewKind::BoundDevice | PeerRelationViewKind::InboundAccessible
            )
        })
}

pub(super) fn refresh_shared_radio(world: &mut World, selected: Option<EndpointId>) {
    let peers: Vec<_> = world
        .resource::<SharedRadioCatalog>()
        .peers
        .keys()
        .copied()
        .filter(|id| selected.is_none_or(|selected| selected == *id))
        .collect();
    for peer in peers {
        request_shared_radio(world, peer);
    }
}

pub(super) fn retry_shared_radio(world: &mut World) {
    let failed: Vec<_> = world
        .resource::<SharedRadioCatalog>()
        .peers
        .iter()
        .filter_map(|(&id, peer)| peer.failed.then_some(id))
        .collect();
    for id in failed {
        request_shared_radio(world, id);
    }
}

fn request_shared_radio(world: &mut World, id: EndpointId) {
    let mut catalog = world.resource_mut::<SharedRadioCatalog>();
    if !catalog
        .peers
        .get(&id)
        .is_some_and(|peer| peer.online && peer.request.is_none())
    {
        return;
    }
    catalog.sequence += 1;
    let sequence = catalog.sequence;
    catalog.peers.get_mut(&id).unwrap().request = Some(sequence);
    world.trigger(AsyncTask::spawn(move |sender| async move {
        let sources = sender
            .list_peer_audio_sources(ListPeerAudioSourcesInvoke {
                endpoint_id: id.to_string(),
            })
            .await;
        let mut result = CommandQueue::default();
        result.push(move |world: &mut World| {
            world
                .resource_mut::<SharedRadioCatalog>()
                .complete(id, sequence, sources);
        });
        Ok(result)
    }));
}

#[derive(Component)]
pub(super) struct SharedRadioSection {
    peer: EndpointId,
    group: Entity,
    rows: Entity,
}

pub(super) fn render_shared_radio(world: &mut World, section: Entity, id: Option<EndpointId>) {
    let data = id.and_then(|id| {
        let peer = world.resource::<SharedRadioCatalog>().peers.get(&id)?;
        let failed = peer.online && peer.failed && peer.request.is_none();
        (!peer.sources.is_empty() || failed).then(|| (id, failed, peer.sources.clone()))
    });
    if let Some(bound) = world.get::<SharedRadioSection>(section)
        && data.as_ref().is_none_or(|(id, ..)| *id != bound.peer)
    {
        let group = bound.group;
        ui_widget::focus::leave_subtree(world, group, section);
        world.despawn(group);
        world.entity_mut(section).remove::<SharedRadioSection>();
    }
    let Some((id, failed, sources)) = data else { return };
    let rows = if let Some(bound) = world.get::<SharedRadioSection>(section) {
        bound.rows
    } else {
        let i18n = world.resource::<I18n>().clone();
        let group = world
            .spawn((
                ChildOf(section),
                Name::new("library-shared-radio"),
                ClassList::new("ordinary-library-section"),
                column(16.0),
            ))
            .id();
        spawn_playback_notice(world, group, Some(id));
        world.spawn((ChildOf(group), heading(i18n.t("library-tab-live"))));
        let rows = world
            .spawn((ChildOf(group), ClassList::new("ordinary-library-rows"), column(4.0)))
            .id();
        world
            .entity_mut(section)
            .insert(SharedRadioSection { peer: id, group, rows });
        rows
    };
    let items = sources
        .into_iter()
        .map(|source| SourceRow::Shared(id, source))
        .collect();
    let retry = failed.then(|| show_source_read_retry(world, rows, move |world| request_shared_radio(world, id)));
    update_source_rows(world, rows, items, retry);
}

fn spawn_playback_notice(world: &mut World, parent: Entity, peer: Option<EndpointId>) {
    world.spawn((
        ChildOf(parent),
        SourcePlaybackNotice(peer),
        Text::default(),
        Node {
            display: Display::None,
            ..default()
        },
        ClassList::new("ordinary-radio-access-status"),
    ));
}

fn sync_playback_notices(
    cache: Option<Res<PlayerStateCache>>,
    catalog: Res<SharedRadioCatalog>,
    i18n: Res<I18n>,
    mut notices: Query<(&SourcePlaybackNotice, &mut Text, &mut Node)>,
) {
    let read_only = cache
        .as_ref()
        .is_some_and(|cache| !cache.current_action_allowed(Permissions::ZONE_TRANSPORT | Permissions::ZONE_QUEUE_EDIT));
    for (notice, mut text, mut node) in &mut notices {
        let key = if notice
            .0
            .is_some_and(|id| catalog.peers.get(&id).is_some_and(|peer| !peer.online))
        {
            Some("library-device-offline")
        } else if read_only {
            Some("resources-zone-read-only")
        } else {
            None
        };
        if let Some(key) = key {
            if node.display != Display::Flex
                || i18n.is_changed()
                || catalog.is_changed()
                || cache.as_ref().is_some_and(|cache| cache.is_changed())
            {
                text.set_if_neq(Text::new(i18n.t(key)));
            }
            if node.display != Display::Flex {
                node.display = Display::Flex;
            }
        } else if node.display != Display::None {
            node.display = Display::None;
        }
    }
}

fn sync_source_play_buttons(
    cache: Option<Res<PlayerStateCache>>,
    catalog: Res<SharedRadioCatalog>,
    buttons: Query<(Entity, &SourcePlayButton, Has<InteractionDisabled>)>,
    mut commands: Commands,
) {
    let allowed = cache
        .is_some_and(|cache| cache.current_action_allowed(Permissions::ZONE_TRANSPORT | Permissions::ZONE_QUEUE_EDIT));
    for (entity, button, disabled) in &buttons {
        let source_available = button
            .peer
            .is_none_or(|peer| catalog.peers.get(&peer).is_some_and(|peer| peer.online));
        let next = !(allowed && source_available);
        if next && !disabled {
            commands.entity(entity).insert(InteractionDisabled);
        } else if !next && disabled {
            commands.entity(entity).remove::<InteractionDisabled>();
        }
    }
}

fn read_saved_live(world: &mut World, owner: Entity, entering: bool) {
    let displayed = entering || ui_widget::focus::is_displayed(world, owner);
    let Some(mut page) = world.get_mut::<LiveLibrary>(owner) else {
        return;
    };
    page.dirty = !displayed;
    page.revision += 1;
    if !displayed {
        return;
    }
    let rev = page.revision;
    let saved = page.saved;
    let has_sources = world
        .get::<Children>(saved)
        .is_some_and(|children| children.iter().any(|child| world.get::<SourceRow>(child).is_some()));
    if !has_sources {
        show_source_status(world, saved, "loading", ReadStatus::Loading, 88.0);
    }
    world.trigger(AsyncTask::spawn(move |sender| async move {
        let sources = sender.list_audio_sources().await;
        let mut result = CommandQueue::default();
        result.push(move |world: &mut World| {
            if !world.get::<LiveLibrary>(owner).is_some_and(|live| live.revision == rev) {
                return;
            }
            let Ok(sources) = sources else {
                show_source_read_retry(world, saved, move |world| read_saved_live(world, owner, false));
                return;
            };
            let rows: Vec<_> = sources
                .into_iter()
                .filter(|source| source.location.kind() == AudioSourceKind::Network)
                .map(SourceRow::Saved)
                .collect();
            let empty = rows
                .is_empty()
                .then(|| show_source_status(world, saved, "resources-no-saved", ReadStatus::Empty, 78.0).0);
            update_source_rows(world, saved, rows, empty);
        });
        Ok(result)
    }));
}

pub(in crate::ui::view) fn show_source_read_retry(
    world: &mut World,
    parent: Entity,
    retry: impl Fn(&mut World) + Send + Sync + Clone + 'static,
) -> Entity {
    let (panel, new) = show_source_status(world, parent, "resources-load-failed", ReadStatus::Failed, 112.0);
    if !new {
        return panel;
    }
    let caption = world.resource::<I18n>().t("catalog-detail-retry");
    let button = shared_status::append_retry(world, panel, caption, retry);
    world.entity_mut(button).insert(Name::new("audio-source-read-retry"));
    shared_status::update_controls(world, panel, ReadStatus::Failed);
    panel
}

pub(in crate::ui::view) fn show_source_status(
    world: &mut World,
    parent: Entity,
    key: &'static str,
    status: ReadStatus,
    height: f32,
) -> (Entity, bool) {
    let obsolete = world.get::<Children>(parent).and_then(|children| {
        children
            .iter()
            .find(|&child| world.get::<SourceListMessage>(child).is_some())
    });
    if let Some(obsolete) = obsolete {
        if world
            .get::<SourceListMessage>(obsolete)
            .is_some_and(|msg| msg.0 == key && msg.1 == status)
        {
            return (obsolete, false);
        }
        ui_widget::focus::leave_subtree(world, obsolete, parent);
        world.despawn(obsolete);
    }
    let caption = world.resource::<I18n>().t(key);
    let panel = shared_status::spawn_status(world, parent, Text::new(caption), height);
    world.entity_mut(panel).insert(SourceListMessage(key, status));
    shared_status::update_controls(world, panel, status);
    (panel, true)
}

fn update_source_rows(world: &mut World, parent: Entity, rows: Vec<SourceRow>, status: Option<Entity>) {
    let i18n = world.resource::<I18n>().clone();
    let previous: Vec<_> = world
        .get::<Children>(parent)
        .into_iter()
        .flat_map(|c| c.iter())
        .collect();
    let mut by_source: std::collections::HashMap<_, _> = previous
        .iter()
        .filter_map(|&entity| world.get::<SourceRow>(entity).map(|row| (row.key(), entity)))
        .collect();
    let mut order = Vec::with_capacity(rows.len() + 1);
    for row in rows {
        let old = by_source.remove(&row.key());
        let entity = if let Some(entity) = old.filter(|&entity| world.get::<SourceRow>(entity) == Some(&row)) {
            entity
        } else {
            let entity = match row.clone() {
                SourceRow::Saved(source) => source_row(
                    world,
                    parent,
                    source.name.clone(),
                    saved_source_caption(&source, &i18n),
                    AudioSourceSelection::Saved {
                        id: source.id,
                        endpoint_id: None,
                    },
                    Some(source),
                    &i18n,
                ),
                SourceRow::Shared(peer, source) => shared_row(world, parent, peer, source, &i18n),
            };
            world.entity_mut(entity).insert(row);
            entity
        };
        order.push(entity);
    }
    order.extend(status);
    let retained: std::collections::HashSet<_> = order.iter().copied().collect();
    for entity in previous {
        if !retained.contains(&entity) {
            ui_widget::focus::leave_subtree(world, entity, parent);
            world.despawn(entity);
        }
    }
    if world
        .get::<Children>(parent)
        .is_none_or(|children| children.as_ref() != order.as_slice())
    {
        world.entity_mut(parent).replace_children(&order);
    }
}

fn saved_source_caption(source: &AudioSource, i18n: &I18n) -> Option<String> {
    if source.published {
        return Some(i18n.t("resources-published"));
    }
    let AudioSourceLocation::Url { url } = &source.location else {
        return None;
    };
    let parsed = url::Url::parse(url).ok()?;
    parsed
        .host_str()
        .filter(|host| *host != source.name.as_str())
        .map(str::to_owned)
}

fn shared_row(
    world: &mut World,
    parent: Entity,
    peer: EndpointId,
    source: PublishedAudioSource,
    i18n: &I18n,
) -> Entity {
    source_row(
        world,
        parent,
        source.name,
        None,
        AudioSourceSelection::Saved {
            id: source.id,
            endpoint_id: Some(peer),
        },
        None,
        i18n,
    )
}

fn source_row(
    world: &mut World,
    parent: Entity,
    title: String,
    provider: Option<String>,
    source: AudioSourceSelection,
    editable: Option<AudioSource>,
    i18n: &I18n,
) -> Entity {
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let row = world
        .spawn((ChildOf(parent), header(), ClassList::new("ordinary-library-audio-row")))
        .id();
    let (button, hovered, tab, mut classes, accessibility) = ds::icon_button_root(title.clone(), ButtonKind::Ghost);
    classes.add("ordinary-library-source-play");
    let peer = match source {
        AudioSourceSelection::Saved { endpoint_id, .. } => endpoint_id,
        _ => None,
    };
    let details = world
        .spawn((
            ChildOf(row),
            SourcePlayButton { peer },
            InteractionDisabled,
            button,
            hovered,
            tab,
            classes,
            accessibility,
            Node::default(),
            children![
                (
                    ClassList::new("ordinary-library-source-mark"),
                    Node::default(),
                    bevy::picking::Pickable::IGNORE,
                    children![ds::button_icon(icons.radio())],
                ),
                (
                    Name::new("library-source-copy"),
                    Node::default(),
                    ClassList::new("ordinary-library-source-copy"),
                    children![(
                        Text::new(title.clone()),
                        ClassList::new("ordinary-library-source-title"),
                        TextLayout::new(Justify::Left, bevy::text::LineBreak::WordOrCharacter),
                        bevy::picking::Pickable::IGNORE
                    )],
                ),
                ds::button_icon(icons.play()),
            ],
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.trigger(Play {
                    source: source.clone(),
                    title: title.clone(),
                });
            }),
        ))
        .id();
    if let Some(provider) = provider {
        let copy = world.get::<Children>(details).expect("source row children")[1];
        world.spawn((
            ChildOf(copy),
            Text::new(provider),
            ClassList::new("ordinary-library-caption"),
            bevy::picking::Pickable::IGNORE,
        ));
    }
    if let Some(entry) = editable {
        let editing = entry.clone();
        let deleting = entry.clone();
        let id = entry.id;
        let published = !entry.published;
        let edit = i18n.t("resources-edit");
        let share = i18n.t(if entry.published {
            "resources-unshare"
        } else {
            "resources-share"
        });
        let delete = i18n.t("resources-delete");
        world.spawn((ChildOf(row), Name::new("radio-source-menu"), ds::compact_action_menu(i18n.t("resources-actions"), icons.more(), bsn_list! {
            @ds::menu_item(bsn_list! { @ds::label(edit, false) ClassList::new("button-label") })
                on(move |event: On<bevy::ui_widgets::Activate>, parents: Query<&ChildOf>, menus: Query<&ds::Popup>, mut commands: Commands| {
                    let Some(opener) = source_menu_trigger(event.entity, &parents, &menus) else { return };
                    let editing = editing.clone();
                    commands.queue(move |world: &mut World| open_editor(world, opener, EditAction::Save(Some(editing))));
                })
            --
            @ds::menu_item(bsn_list! { @ds::label(share, false) ClassList::new("button-label") })
                on(move |_: On<bevy::ui_widgets::Activate>, mut commands: Commands| {
                    commands.trigger(AsyncTask::spawn(move |sender| async move {
                        let ok = sender.set_audio_source_published(SetAudioSourcePublishedInvoke { id, published }).await.is_ok();
                        let mut queue = CommandQueue::default();
                        if !ok {
                            queue.push(|world: &mut World| {
                                world.trigger(WarningEvent {
                                    i18n_key: "resources-action-failed".into(),
                                    args: HashMap::new(),
                                });
                            });
                        }
                        Ok(queue)
                    }));
                })
            --
            Node::default() ClassList::new("ordinary-menu-separator") Pickable::IGNORE
            --
            @ds::menu_item(bsn_list! { @ds::label(delete, false) ClassList::new("button-label") }) ClassList::new("menu-item button-danger")
                on(move |event: On<bevy::ui_widgets::Activate>, parents: Query<&ChildOf>, menus: Query<&ds::Popup>, mut commands: Commands| {
                    let Some(opener) = source_menu_trigger(event.entity, &parents, &menus) else { return };
                    let deleting = deleting.clone();
                    commands.queue(move |world: &mut World| open_editor(world, opener, EditAction::Delete(deleting)));
                })
        })));
    }
    row
}

fn source_menu_trigger(item: Entity, parents: &Query<&ChildOf>, menus: &Query<&ds::Popup>) -> Option<Entity> {
    let panel = parents.get(item).ok()?.parent();
    let root = parents.get(panel).ok()?.parent();
    menus.get(root).ok().map(|menu| menu.trigger)
}

#[derive(Clone)]
enum EditAction {
    Save(Option<AudioSource>),
    Delete(AudioSource),
}

#[derive(Component)]
struct Submit {
    root: Entity,
    name: Option<Entity>,
    address: Option<Entity>,
    error: Entity,
    action: EditAction,
    busy: bool,
}

fn open_editor(world: &mut World, opener: Entity, action: EditAction) {
    let Ok(layer) = world.query_filtered::<Entity, With<PopupLayer>>().single(world) else {
        return;
    };
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let (title, verb) = match &action {
        EditAction::Save(Some(_)) => ("resources-edit-source", "resources-save"),
        EditAction::Save(None) => ("resources-save-source", "resources-save"),
        EditAction::Delete(_) => ("resources-delete-source", "resources-delete"),
    };
    let description = if let EditAction::Delete(source) = &action {
        let mut args = FluentArgs::new();
        args.set("name", source.name.as_str());
        Some(i18n.t_args("resources-delete-source-description", &args))
    } else {
        None
    };
    let delete = description.is_some();
    let Some((root, panel, shell)) = mount_source_dialog(
        world,
        layer,
        "library-audio-source",
        opener,
        (i18n.t(title), description),
        i18n.t("resources-cancel"),
        icons.x(),
    ) else {
        return;
    };
    if let Some(mut classes) = world.get_mut::<ClassList>(panel) {
        classes.add("ordinary-radio-dialog");
        if delete {
            classes.add("ordinary-radio-delete-dialog");
        }
    }
    let (address, name) = match &action {
        EditAction::Save(existing) => {
            let initial_value = match existing {
                Some(AudioSource {
                    location: AudioSourceLocation::Url { url },
                    ..
                }) => url.clone(),
                _ => String::new(),
            };
            let address = source_field(
                world,
                shell.body,
                i18n.t("resources-source-address"),
                Some(i18n.t("resources-source-address-hint")),
                TextInputProps {
                    placeholder: "https://".into(),
                    initial_value,
                    ..crate::ui::widget::user_text_input::external_source_url()
                },
            );
            let name = source_field(
                world,
                shell.body,
                i18n.t("resources-name"),
                None,
                TextInputProps {
                    initial_value: existing.as_ref().map(|source| source.name.clone()).unwrap_or_default(),
                    ..crate::ui::widget::user_text_input::optional_name()
                },
            );
            if let Some(close) = world
                .get::<Children>(shell.header)
                .and_then(|children| children.iter().find(|&child| world.get::<AutoFocus>(child).is_some()))
            {
                world.entity_mut(close).remove::<AutoFocus>();
            }
            world.entity_mut(root).insert(ds::ModalInitialFocus(address));
            if existing.as_ref().is_some_and(|source| source.published) {
                world.spawn((
                    ChildOf(shell.body),
                    Text::new(i18n.t("resources-published")),
                    Node::default(),
                    ClassList::new("ordinary-radio-published"),
                ));
            }
            (Some(address), Some(name))
        }
        EditAction::Delete(_) => {
            if let Some(close) = world
                .get::<Children>(shell.header)
                .and_then(|children| children.iter().find(|&child| world.get::<AutoFocus>(child).is_some()))
            {
                world.despawn(close);
            }
            (None, None)
        }
    };
    let error = world
        .spawn((
            ChildOf(shell.body),
            Text::new(""),
            Node {
                display: Display::None,
                ..default()
            },
            ClassList::new("ordinary-external-form-error"),
        ))
        .id();
    let save_disabled = address.is_some_and(|address| {
        world
            .get::<TextInputValue>(address)
            .is_none_or(|value| value.0.trim().is_empty())
    });
    let cancel = world
        .spawn((
            ChildOf(shell.footer),
            ds::labelled_button(
                i18n.t("resources-cancel"),
                if delete {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Ghost
                },
                None,
            ),
            observe(|event: On<TapActivate>, mut commands: Commands| {
                commands.trigger(RequestClose { source: event.entity })
            }),
        ))
        .id();
    if delete {
        world.entity_mut(root).insert(ds::ModalInitialFocus(cancel));
    }
    let mut button = world.spawn((
        ChildOf(shell.footer),
        ds::labelled_button(
            i18n.t(verb),
            if delete {
                ButtonKind::Destructive
            } else {
                ButtonKind::Primary
            },
            None,
        ),
        Submit {
            root,
            name,
            address,
            error,
            action,
            busy: false,
        },
        observe(submit),
    ));
    if save_disabled {
        button.insert(InteractionDisabled);
    }
}

fn sync_save_buttons(
    forms: Query<(Entity, &Submit, Has<InteractionDisabled>)>,
    fields: Query<&TextInputValue>,
    mut commands: Commands,
) {
    for (button, form, disabled) in &forms {
        let Some(address) = form.address else { continue };
        let empty = fields.get(address).is_ok_and(|value| value.0.trim().is_empty());
        let should_disable = form.busy || empty;
        if should_disable && !disabled {
            commands.entity(button).insert(InteractionDisabled);
        } else if !should_disable && disabled {
            commands.entity(button).remove::<InteractionDisabled>();
        }
    }
}

fn source_field(
    world: &mut World,
    parent: Entity,
    label: String,
    hint: Option<String>,
    props: TextInputProps,
) -> Entity {
    let mut accessible = accesskit::Node::new(accesskit::Role::TextInput);
    accessible.set_label(label.clone());
    if let Some(hint) = &hint {
        accessible.set_description(hint.clone());
    }
    let field = world
        .spawn((
            ChildOf(parent),
            ui_widget::dialog_field(&label, (AccessibilityNode(accessible), ui_widget::dialog_input(props))),
        ))
        .id();
    let input = world
        .get::<Children>(field)
        .expect("dialog field contains label and input")[1];
    if let Some(hint) = hint {
        world.spawn((
            ChildOf(field),
            Node::default(),
            Text::new(hint),
            ClassList::new("ordinary-radio-address-hint"),
        ));
    }
    input
}

fn submit(
    event: On<TapActivate>,
    mut forms: Query<&mut Submit>,
    fields: Query<&TextInputValue>,
    i18n: Res<I18n>,
    mut errors: Query<(&mut Text, &mut Node)>,
    mut commands: Commands,
) {
    let Ok(mut form) = forms.get_mut(event.entity) else {
        return;
    };
    if form.busy {
        return;
    }
    let button = event.entity;
    let mut display_error = |key| {
        if let Ok((mut text, mut node)) = errors.get_mut(form.error) {
            text.0 = i18n.t(key);
            node.display = Display::Flex;
        }
    };
    let read = |entity: Option<Entity>| {
        entity
            .and_then(|id| fields.get(id).ok())
            .map(|value| value.0.trim())
            .unwrap_or_default()
    };
    let task = match &form.action {
        EditAction::Save(existing) => {
            let address = read(form.address);
            let Some(parsed) = url::Url::parse(address)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            else {
                display_error("resources-invalid-address");
                return;
            };
            let Ok(name) = lianyin_share::user_text::normalize_optional_name(read(form.name)) else {
                display_error("resources-invalid-name");
                return;
            };
            let name = if name.is_empty() {
                parsed
                    .host_str()
                    .unwrap_or_default()
                    .chars()
                    .take(lianyin_share::user_text::NAME_MAX_CHARACTERS)
                    .collect()
            } else {
                name
            };
            let request = SaveAudioSourceInvoke {
                id: existing.as_ref().map(|source| source.id),
                default_zone_id: existing.as_ref().and_then(|source| source.default_zone_id.clone()),
                name,
                location: AudioSourceLocation::Url {
                    url: address.to_owned(),
                },
            };
            AsyncTask::spawn(move |sender| async move {
                Ok(finish_edit(button, sender.save_audio_source(request).await.is_ok()))
            })
        }
        EditAction::Delete(source) => {
            let id = source.id;
            AsyncTask::spawn(move |sender| async move {
                Ok(finish_edit(
                    button,
                    sender.delete_audio_source(DeleteAudioSourceInvoke { id }).await.is_ok(),
                ))
            })
        }
    };
    if let Ok((mut error, mut node)) = errors.get_mut(form.error) {
        error.0.clear();
        node.display = Display::None;
    }
    form.busy = true;
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(task);
}

fn finish_edit(button: Entity, ok: bool) -> CommandQueue {
    let mut queue = CommandQueue::default();
    queue.push(move |world: &mut World| {
        let Some(mut form) = world.get_mut::<Submit>(button) else {
            return;
        };
        if ok {
            let root = form.root;
            world.trigger(RequestClose { source: root });
            return;
        }
        form.busy = false;
        let error = form.error;
        world.entity_mut(button).remove::<InteractionDisabled>();
        let message = world.resource::<I18n>().t("resources-action-failed");
        if let Some(mut text) = world.get_mut::<Text>(error) {
            text.0 = message;
        }
        if let Some(mut node) = world.get_mut::<Node>(error) {
            node.display = Display::Flex;
        }
    });
    queue
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::identity::PeerRelationViewKind;

    #[test]
    fn remote_sharing_play_button_follows_current_zone() {
        use lianyin_share::structs::player_state::{
            ZoneAuthoritySummary, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneSyncState,
        };
        let mut app = App::new();
        app.init_resource::<PlayerStateCache>()
            .init_resource::<SharedRadioCatalog>()
            .add_systems(Update, sync_source_play_buttons);
        let target = crate::zone_test_support::target("test");
        let button = app.world_mut().spawn(SourcePlayButton { peer: None }).id();
        for (revision, allowed) in [(1, true), (2, false)] {
            app.world_mut()
                .resource_mut::<PlayerStateCache>()
                .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(target.host_endpoint_id),
                    control_authority_revision: revision,
                    authority: ZoneControlAuthorityState::Active { target: target.clone() },
                    summaries: vec![ZoneAuthoritySummary {
                        zone_id: target.zone_id.clone(),
                        sync_state: ZoneSyncState::Disabled,
                        snapshot_version: Some(revision),
                        can_accept_controls: allowed,
                        is_available: true,
                    }],
                });
            app.update();
            assert_eq!(app.world().get::<InteractionDisabled>(button).is_none(), allowed);
        }
    }

    #[test]
    fn remote_sharing_retains_focused_radio_retry_for_the_same_peer() {
        use bevy::input_focus::{FocusCause, InputFocus};
        let mut world = World::new();
        world.insert_resource(crate::i18n::build_i18n("en"));
        world.init_resource::<InputFocus>();
        world.init_resource::<SharedRadioCatalog>();
        let section = world.spawn_empty().id();
        let peer = crate::zone_test_support::target("fixture").host_endpoint_id;
        world.resource_mut::<SharedRadioCatalog>().peers.insert(
            peer,
            SharedRadioPeer {
                online: true,
                failed: true,
                ..default()
            },
        );
        render_shared_radio(&mut world, section, Some(peer));
        world.flush();
        let mut buttons = world.query_filtered::<Entity, With<shared_status::SharedReadRetry>>();
        let retry = buttons.single(&world).unwrap();
        world.resource_mut::<InputFocus>().set(retry, FocusCause::Navigated);
        render_shared_radio(&mut world, section, Some(peer));
        assert_eq!(buttons.single(&world).unwrap(), retry);
        assert_eq!(world.resource::<InputFocus>().get(), Some(retry));
        world.trigger(ui_widget::TapActivate { entity: retry });
        world.flush();
        assert!(world.resource::<SharedRadioCatalog>().peers[&peer].request.is_some());
        render_shared_radio(&mut world, section, Some(peer));
        assert!(world.get_entity(retry).is_err());
    }

    #[test]
    fn remote_sharing_keeps_radio_offline_and_drops_revoked_results() {
        let peer = crate::zone_test_support::target("fixture").host_endpoint_id;
        let mut snapshot = crate::ui::ui_event::browse_snapshot(&[&peer.to_string()]);
        let info = &mut snapshot.clients_mut()[0];
        info.relationship_view.facts.effective_remote_permissions = Some(Permissions::AUDIO_SOURCE_READ);
        info.relationship_view.facts.kinds = vec![PeerRelationViewKind::BoundDevice];
        let mut world = World::new();
        world.init_resource::<SharedRadioCatalog>();
        let mut catalog = world.resource_mut::<SharedRadioCatalog>();
        assert_eq!(
            SharedRadioCatalog::update_peers(catalog.reborrow(), std::slice::from_ref(info)),
            [peer]
        );
        catalog.peers.get_mut(&peer).unwrap().request = Some(1);
        let source = PublishedAudioSource {
            id: uuid::Uuid::nil(),
            name: "Live".into(),
            kind: AudioSourceKind::Network,
        };
        catalog.complete(peer, 1, Ok(vec![source.clone()]));
        world.clear_trackers();
        let mut catalog = world.resource_mut::<SharedRadioCatalog>();
        assert!(SharedRadioCatalog::update_peers(catalog.reborrow(), std::slice::from_ref(info)).is_empty());
        assert!(
            !catalog.is_changed(),
            "an identical relationship notification must leave the directory clean"
        );
        info.is_reachable = false;
        assert!(SharedRadioCatalog::update_peers(catalog.reborrow(), std::slice::from_ref(info)).is_empty());
        assert_eq!(catalog.peers[&peer].sources, [source.clone()]);
        assert!(!catalog.peers[&peer].online);

        info.is_reachable = true;
        assert_eq!(
            SharedRadioCatalog::update_peers(catalog.reborrow(), std::slice::from_ref(info)),
            [peer]
        );
        catalog.peers.get_mut(&peer).unwrap().request = Some(2);
        catalog.complete(peer, 2, Err(anyhow::anyhow!("temporarily unavailable")));
        assert!(catalog.peers[&peer].failed);
        assert_eq!(catalog.peers[&peer].sources, [source.clone()]);

        info.relationship_view.facts.effective_remote_permissions = Some(Permissions::LIB_READ_META);
        assert!(SharedRadioCatalog::update_peers(catalog.reborrow(), std::slice::from_ref(info)).is_empty());
        catalog.complete(peer, 2, Ok(vec![source]));
        assert!(catalog.peers.is_empty());
    }
}
