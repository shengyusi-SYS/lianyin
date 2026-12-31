//! Home reads the controlled Zone. Personal queue browsing and preview gestures
//! do not change playback or start an independent subscription.
use super::*;
use crate::{
    i18n::I18n,
    ui::{
        layout::ShellToolbarMetrics,
        playback_projection::{current_zone::CurrentZonePlaybackProjection, playback_control_for_display},
        player_state_cache::PlayerStateCache,
        widget::{
            catalog_cover::{CatalogCover, CatalogCoverCrop, CatalogCoverFallback},
            control_bar::CtrlPlay,
            current_music_like as like,
        },
    },
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    invoke::{GetZoneQueueWindowInvoke, GetZoneQueuesInvoke},
    permission::Permissions,
    player_state::PlaybackControlAction,
    query::PlayCursor,
    zone_control::{ZoneEntryRef, ZoneQueueReadVersion, ZoneQueueVersionState},
};
use std::borrow::Cow;
use ui_widget::design_system::{self as ds, ButtonKind};

#[derive(Component)]
pub(super) struct Active;
#[derive(Component)]
pub(super) struct Collections(pub Entity);
#[derive(Component)]
pub(super) struct HasContent(pub bool);

#[derive(PartialEq, Eq, Clone)]
struct Preview {
    entry: ZoneEntryRef,
    version: Option<ZoneQueueReadVersion>,
    directory: Option<u64>,
}

/// Only the kind of content controls the tree. Song metadata, transport and
/// permissions can change without replacing the focusable buttons.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CurrentKind {
    live: bool,
    like: bool,
}

#[derive(Component)]
struct Binding(Entity, Field);

enum Field {
    Title,
    Zone,
    Caption,
    Cover,
}

struct Current<'a> {
    zone: &'a str,
    title: &'a str,
    caption: Cow<'a, str>,
    cover: &'a str,
    kind: CurrentKind,
}

#[derive(Component)]
pub(super) struct Listening {
    owner: Entity,
    current: Option<CurrentKind>,
    tokens: (Uuid, Uuid),
    failed_personal: bool,
    failed_preview: bool,
    preview: Option<Preview>,
    loaded: Option<(u64, u64)>,
    personal: Option<(u64, Option<MusicMeta>)>,
    ready: Option<(Option<String>, u64, bool)>,
    welcome: bool,
}

#[derive(Component)]
pub(super) struct ListenAction {
    owner: Entity,
    // Only the primary action has a caption and a transport glyph.
    caption: Option<&'static str>,
}

pub(super) fn section(owner: Entity, keys: HomeLoadKeys) -> impl Bundle {
    (
        Listening {
            owner,
            tokens: (keys.library_token, keys.musiclists_token),
            failed_personal: false,
            failed_preview: false,
            current: None,
            preview: None,
            loaded: None,
            personal: None,
            ready: None,
            welcome: false,
        },
        Name::new("home-listening"),
        crate::ui::widget::control_bar::OrdinaryPlaybackColors,
        ClassList::new("home-listening"),
        Node {
            display: Display::None,
            ..default()
        },
        children![
            (Node::default(), ClassList::new("home-current")),
            (
                Node {
                    display: Display::None,
                    ..default()
                },
                ClassList::new("home-preview")
            ),
            (
                Node {
                    display: Display::None,
                    ..default()
                },
                ClassList::new("home-start")
            )
        ],
    )
}

fn play_action(projection: &CurrentZonePlaybackProjection) -> &'static str {
    let Some(state) = projection.displayed_snapshot() else {
        return "home-play";
    };
    let control = playback_control_for_display(state.playback_control, state.playback_state);
    let retry = crate::ui::playback_projection::can_retry_source(state);
    if retry {
        "home-retry-play"
    } else if control.next_action == PlaybackControlAction::Pause {
        "home-pause"
    } else if crate::ui::playback_projection::common_source_problem(state).is_some() {
        "home-play"
    } else if state
        .playback_position
        .as_ref()
        .is_some_and(|position| position.current_ms > 0)
    {
        "home-resume"
    } else {
        "home-play"
    }
}

fn play_content(action: &'static str, icons: &SvgIconsArc, i18n: &I18n) -> impl Bundle + use<> {
    let icon = if action == "home-pause" {
        icons.pause_filled()
    } else {
        icons.play_filled()
    };
    children![ds::button_icon(icon), ds::button_label(i18n.t(action))]
}

fn current<'a>(
    projection: &'a CurrentZonePlaybackProjection,
    cache: &'a PlayerStateCache,
    i18n: &I18n,
    byline: &'a mut String,
) -> Option<Current<'a>> {
    use std::borrow::Cow::{Borrowed, Owned};
    let layout = projection.presentation();
    let state = projection.displayed_snapshot().filter(|_| !layout.idle)?;
    let target = projection.target()?;
    let retry = crate::ui::playback_projection::can_retry_source(state);
    let caption = if retry {
        Owned(i18n.t("home-interrupted"))
    } else if let Some(problem) = crate::ui::playback_projection::common_source_problem(state)
        && !problem.retryable
    {
        Owned(i18n.t(problem.message))
    } else if layout.preparing_source && !layout.retain_track_details {
        Owned(i18n.t("loading"))
    } else {
        match (projection.artist_text(), state.album.as_deref().unwrap_or_default()) {
            ("", "") if layout.live => Owned(i18n.t("player-queue-live")),
            (artist, "") => Borrowed(artist),
            ("", album) => Borrowed(album),
            (artist, album) => {
                byline.clear();
                byline.push_str(artist);
                byline.push_str(" · ");
                byline.push_str(album);
                Borrowed(byline.as_str())
            }
        }
    };
    Some(Current {
        zone: cache.zone_display_name(target).unwrap_or_default(),
        title: projection.title_text(),
        caption,
        cover: projection.displayed_cover().unwrap_or_default(),
        kind: CurrentKind {
            live: layout.live,
            like: state.music_id.is_some() && crate::playback_display::uses_song_metadata(state),
        },
    })
}

fn preview<'a>(
    projection: &CurrentZonePlaybackProjection,
    cache: &PlayerStateCache,
    previous: Option<&'a Preview>,
) -> Option<Cow<'a, Preview>> {
    let state = projection.displayed_snapshot()?;
    let target = projection.target()?;
    let PlayCursor::ExplicitEntry { entry_id } = state.play_cursor.as_ref()? else {
        return None;
    };
    let queue_id = state.music_list_id.as_ref()?;
    let observed = cache.current_observed_snapshot(target);
    let version = match observed.and_then(|snapshot| snapshot.queues.iter().find(|queue| &queue.queue_id == queue_id)) {
        Some(queue) => match &queue.state {
            ZoneQueueVersionState::Deleted => return None,
            ZoneQueueVersionState::Available {
                baseline_revision,
                working_order,
            } => Some((*baseline_revision, working_order)),
        },
        None => None,
    };
    let directory = observed.map(|s| s.workspace.revision);
    // Progress and permission updates do not change the queue window.
    if let Some(previous) = previous
        && previous.entry.target == *target
        && previous.entry.queue_id == *queue_id
        && previous.entry.entry_id == *entry_id
        && previous.directory == directory
        && previous
            .version
            .as_ref()
            .map(|v| (v.baseline_revision, &v.working_order))
            == version
    {
        return Some(Cow::Borrowed(previous));
    }
    Some(Cow::Owned(Preview {
        entry: ZoneEntryRef {
            target: target.clone(),
            queue_id: queue_id.clone(),
            entry_id: entry_id.clone(),
        },
        version: version.map(|(baseline_revision, working_order)| ZoneQueueReadVersion {
            baseline_revision,
            working_order: working_order.clone(),
        }),
        directory,
    }))
}

fn show(node: &mut Mut<Node>, visible: bool) {
    let display = if visible { Display::Flex } else { Display::None };
    if node.display != display {
        node.display = display;
    }
}

#[derive(bevy::ecs::system::SystemParam)]
pub(super) struct Catalog<'w, 's> {
    loads: Query<'w, 's, (Ref<'static, HomeCollectionLoad>, Option<Ref<'static, HasContent>>)>,
    shared: Option<Res<'w, super::super::library::RemoteLibraryTabData>>,
    local: Option<Res<'w, crate::FrontendStartupOptions>>,
}

impl Catalog<'_, '_> {
    fn changed(&self) -> bool {
        self.shared.as_ref().is_some_and(|data| data.is_changed())
            || self
                .loads
                .iter()
                .any(|(load, has)| load.is_changed() || has.is_some_and(|s| s.is_changed()))
    }

    fn local_only(&self) -> bool {
        self.local.as_ref().is_some_and(|options| options.local_preview)
    }

    fn ready_or_empty(&self, view: &mut Mut<Listening>, entity: Entity, commands: &mut Commands) -> bool {
        let Some((lib, has_libraries)) = self.loads.iter().find(|(lib, _)| lib.token == view.tokens.0) else {
            return false;
        };
        let Some((lists, has_lists)) = self.loads.iter().find(|(lists, _)| lists.token == view.tokens.1) else {
            return false;
        };
        let key = (lib.generation, lists.generation);
        if view.loaded != Some(key) {
            view.loaded = Some(key);
            view.failed_personal = false;
            if matches!(view.personal, Some((0, _))) {
                view.personal = None;
            }
            commands.trigger(load_personal(entity, key));
        }
        let shared = !self.local_only()
            && self
                .shared
                .as_ref()
                .is_some_and(|data| data.tabs.iter().any(|(_, _, items)| !items.is_empty()));
        !shared
            && lib.status == HomeContentLoadStatus::Ready
            && lists.status == HomeContentLoadStatus::Ready
            && has_libraries.is_some_and(|h| !h.0)
            && has_lists.is_some_and(|h| !h.0)
            && matches!(view.personal, Some((0, _)))
    }
}

impl Listening {
    pub(super) fn retry_failed(mut view: Mut<Self>) {
        if view.failed_personal {
            view.loaded = None;
        }
        if view.failed_preview {
            view.preview = None;
        }
    }
}

#[derive(bevy::ecs::system::SystemParam)]
pub(super) struct Panel<'w, 's> {
    slots: Query<'w, 's, (Entity, &'static mut Listening, &'static Children)>,
    nodes: Query<'w, 's, &'static mut Node>,
    groups: Query<'w, 's, (Entity, &'static Collections)>,
    actions: Query<'w, 's, (Entity, &'static mut ListenAction, Has<InteractionDisabled>)>,
    fields: Query<
        'w,
        's,
        (
            Entity,
            &'static Binding,
            Option<&'static mut Text>,
            Option<&'static CatalogCover>,
        ),
    >,
    byline: Local<'s, String>,
}

impl Panel<'_, '_> {
    fn display(&mut self, entity: Entity, visible: bool) {
        if let Ok(mut node) = self.nodes.get_mut(entity) {
            show(&mut node, visible);
        }
    }
}

pub(super) fn sync(
    mut commands: Commands,
    pages: Query<(), With<Active>>,
    mut panel: Panel,
    catalog: Catalog,
    navigation: Option<Res<PageNavigationState>>,
    metrics: Option<Res<ShellToolbarMetrics>>,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    cache: Option<Res<PlayerStateCache>>,
    icons: Option<Res<ResSvgIcons>>,
    i18n: Option<Res<I18n>>,
) {
    let Some(page) = navigation
        .as_ref()
        .and_then(|nav| nav.current())
        .and_then(|route| route.instance())
    else {
        return;
    };
    if !pages.contains(page) {
        return;
    }
    let (Some(icons), Some(i18n)) = (icons, i18n) else {
        return;
    };
    let dirty = navigation.as_ref().is_some_and(|s| s.is_changed())
        || metrics.as_ref().is_some_and(|s| s.is_changed())
        || projection.as_ref().is_some_and(|s| s.is_changed())
        || cache.as_ref().is_some_and(|s| s.is_changed())
        || catalog.changed();
    let Some((entity, mut view, children)) = panel.slots.iter_mut().find(|(_, slot, _)| slot.owner == page) else {
        return;
    };
    if !(dirty || view.is_changed()) {
        return;
    }
    let &[now, following, start] = children.as_ref() else {
        return;
    };
    let selection = projection.as_deref().zip(cache.as_deref());
    let next = selection.and_then(|(p, c)| current(p, c, &i18n, &mut panel.byline));
    let playing = next.is_some();
    let action = projection.as_deref().map(play_action).unwrap_or("home-play");
    let capabilities = cache
        .as_ref()
        .and_then(|c| c.current_playback_capabilities())
        .unwrap_or_default();
    let allowed = capabilities.allows(Permissions::ZONE_TRANSPORT);
    let kind = next.as_ref().map(|data| data.kind);
    let replaced = view.current != kind;
    if replaced {
        let mut slot = commands.entity(now);
        slot.despawn_children();
        if let Some(display) = &next {
            slot.insert(current_content(entity, display, action, allowed, &icons.icons, &i18n));
        }
        view.current = kind;
    } else if let Some(display) = &next {
        for (field, Binding(owner, part), text, cover) in &mut panel.fields {
            if *owner != entity {
                continue;
            }
            let next = match part {
                Field::Zone => display.zone,
                Field::Title => display.title,
                Field::Caption => display.caption.as_ref(),
                Field::Cover => {
                    if cover.is_some_and(|cover| !cover.matches(display.cover, None)) {
                        let hash = display.cover.to_owned();
                        if hash.is_empty() {
                            commands.queue(move |world: &mut World| {
                                if world.entities().contains(field) {
                                    CatalogCover::bind(world, field, hash, None)
                                }
                            });
                        } else {
                            // Keep the artwork until the new local read settles.
                            // The new binding alone invalidates the old request.
                            commands.entity(field).try_insert(CatalogCover::new(hash, None));
                        }
                    }
                    continue;
                }
            };
            if let Some(mut text) = text
                && text.as_str() != next
            {
                next.clone_into(&mut text.0);
            }
        }
    }
    // The transport button and its focus survive pause/resume. Queue
    // rows are also retained when the controller's permissions change.
    for (button, mut binding, disabled) in &mut panel.actions {
        if binding.owner != entity || (replaced && binding.caption.is_some()) {
            continue;
        }
        if disabled == allowed {
            if allowed {
                commands.entity(button).try_remove::<InteractionDisabled>();
            } else {
                commands.entity(button).try_insert(InteractionDisabled);
            }
        }
        if playing && binding.caption.is_some_and(|previous| previous != action) {
            commands
                .entity(button)
                .despawn_children()
                .try_insert(play_content(action, &icons.icons, &i18n));
            binding.caption = Some(action);
        }
    }
    let preview_width = metrics
        .as_ref()
        .is_some_and(|m| m.width >= 768. || (m.width >= 660. && m.viewport_height <= 640.));
    let wanted = selection
        .filter(|_| playing && preview_width)
        .and_then(|(p, c)| preview(p, c, view.preview.as_ref()));
    if view.preview.as_ref() != wanted.as_deref() {
        let wanted = wanted.map(Cow::into_owned);
        // Keep the same queue mounted until its new window is ready. A different
        // queue or zone invalidates the links and must remove them immediately.
        let same_queue =
            view.preview.as_ref().zip(wanted.as_ref()).is_some_and(|(old, new)| {
                old.entry.target == new.entry.target && old.entry.queue_id == new.entry.queue_id
            });
        if !same_queue {
            commands.queue(move |world: &mut World| {
                ui_widget::retained::sync(world, following, &[], entity);
            });
            if let Ok(mut node) = panel.nodes.get_mut(following) {
                show(&mut node, false);
            }
        }
        if let Some(key) = &wanted {
            let name = cache
                .as_ref()
                .and_then(|c| c.current_observed_snapshot(&key.entry.target))
                .and_then(|s| s.workspace.queues.iter().find(|q| q.id == key.entry.queue_id))
                .map(|q| q.name.clone());
            commands.trigger(load_preview(entity, following, key.clone(), name));
        }
        view.preview = wanted;
        view.failed_preview = false;
    }
    if playing && !replaced {
        return;
    }
    let welcome = !playing && catalog.ready_or_empty(&mut view, entity, &mut commands);
    let personal = view.personal.as_ref().filter(|(total, _)| *total > 0 && !playing);
    let can_play = capabilities.allows(Permissions::ZONE_TRANSPORT | Permissions::ZONE_QUEUE_EDIT);
    let ready = personal.map(|(n, first)| (first.as_ref().map(|t| t.id.to_string()), *n, can_play));
    if view.welcome != welcome || view.ready != ready {
        let mut slot = commands.entity(start);
        slot.despawn_children();
        if welcome {
            slot.insert(first_use(&icons.icons, &i18n, catalog.local_only()));
        } else if let Some((n, first)) = personal {
            slot.insert(ready_content(*n, first.clone(), can_play, &icons.icons, &i18n));
        }
        view.ready = ready;
        view.welcome = welcome;
    }
    let visible = playing || welcome || view.ready.is_some();
    panel.display(entity, visible);
    panel.display(now, playing);
    panel.display(start, !playing);
    for (group, owner) in &panel.groups {
        if owner.0 == page
            && let Ok(mut node) = panel.nodes.get_mut(group)
        {
            show(&mut node, !welcome);
        }
    }
}

fn load_personal(entity: Entity, key: (u64, u64)) -> AsyncTask {
    AsyncTask::spawn(async move |sender| {
        let mut commands = CommandQueue::default();
        let result = crate::ui::view::music::personal_tracks(&sender, 1).await;
        commands.push(move |world: &mut World| {
            if let Some(mut view) = world.get_mut::<Listening>(entity)
                && view.loaded == Some(key)
            {
                match result {
                    Ok((n, items)) => view.personal = Some((n, items.into_iter().next())),
                    Err(error) => {
                        view.failed_personal = true;
                        warn!(%error,"Home music count unavailable");
                    }
                }
            }
        });
        Ok(commands)
    })
}

mod preview_window;
use preview_window::load_preview;

mod presentation;
use presentation::{current_content, first_use, ready_content};
