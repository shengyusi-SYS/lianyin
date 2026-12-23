//! Stable menu bodies within one actual Queue action scope.
use super::*;

#[derive(Component)]
struct ToolbarMenu {
    owner: Entity,
}

pub(super) fn mount(world: &mut World, owner: Entity, toolbar: &Toolbar) {
    world.entity_mut(toolbar.more).insert(ToolbarMenu { owner });
    let popup = world.get::<ds::Popup>(toolbar.more).expect("queue action menu");
    let (trigger, panel) = (popup.trigger, popup.panel);
    world
        .entity_mut(panel)
        .insert(ClassList::new("menu ly-action-menu-panel compact"));
    let mut accessible = accesskit::Node::new(accesskit::Role::Button);
    accessible.set_label(world.resource::<crate::i18n::I18n>().t("player-more"));
    world
        .entity_mut(trigger)
        .insert((bevy::a11y::AccessibilityNode(accessible), Name::new("queue-actions")));
}

pub(super) fn install(app: &mut App) {
    app.add_observer(on_open);
}

fn on_open(
    ev: On<Insert<MenuFocusState>>,
    panels: Query<(&MenuFocusState, &ChildOf)>,
    menus: Query<&ToolbarMenu>,
    mut commands: Commands,
) {
    let Ok((MenuFocusState::Opening(_), parent)) = panels.get(ev.entity) else {
        return;
    };
    let Ok(menu) = menus.get(parent.parent()) else { return };
    let owner = menu.owner;
    let panel = ev.entity;
    commands.queue(move |world: &mut World| {
        // Reuse the last body while its scope and inputs are valid.
        if world
            .get::<Children>(panel)
            .is_some_and(|children| !children.is_empty())
        {
            return;
        }
        let Some(scope) = MenuScope::current(world, owner) else {
            return;
        };
        render_actions(world, owner, &scope, panel);
    });
}

#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(super) struct MenuScope {
    pub(super) target: ZoneTarget,
    pub(super) queue: String,
    authority_revision: u64,
    authority: Option<lianyin_share::structs::invoke::PlaybackAuthorityGuard>,
    pub(super) exists: bool,
}

impl MenuScope {
    pub(super) fn owns_directory(
        cache: &PlayerStateCache,
        source: &PlaylistPageSourceContext,
        directory: &AllPlaylistsMeta,
    ) -> bool {
        route_guard::playlist_page_owner_is_current(cache, source)
            && directory.target.as_ref() == Some(&source.source_target)
    }

    pub(super) fn current(world: &World, owner: Entity) -> Option<Self> {
        let cache = world.get_resource::<PlayerStateCache>()?;
        let source = world.get::<PlaylistPageSourceContext>(owner)?;
        let directory = world.get::<AllPlaylistsMeta>(owner)?;
        Self::owns_directory(cache, source, directory).then(|| Self {
            target: source.source_target.clone(),
            queue: source.queue_id.clone(),
            authority_revision: source.authority_revision,
            authority: cache.current_playback_guard(),
            exists: directory.queues.iter().any(|queue| queue.id == source.queue_id),
        })
    }

    pub(super) fn matches_authority(&self, cache: &PlayerStateCache) -> bool {
        self.authority == cache.current_playback_guard()
    }

    pub(super) fn action_allowed(
        &self,
        action: Action,
        current: &PlaylistCurrentSort,
        source: &PlaylistPageSourceContext,
        cache: &PlayerStateCache,
    ) -> bool {
        self.exists
            && current.playlist_id == self.queue
            && current.write_gate.is_ready()
            && match action {
                Action::Save | Action::Copy => true,
                Action::Sort => {
                    !playlist_sort_button_disabled(current) && route_guard::playlist_queue_edit_allowed(cache, source)
                }
                Action::Delete => {
                    !playlist_membership_edit_disabled(current)
                        && route_guard::playlist_queue_edit_allowed(cache, source)
                }
            }
    }
}

fn label(world: &mut World, parent: Entity, value: &str) {
    let mut tree = world.query::<&Children>();
    let text = tree
        .query(world)
        .iter_descendants(parent)
        .find(|&child| world.get::<Text>(child).is_some() && world.get::<ZoneLabel>(child).is_none());
    if let Some(mut text) = text.and_then(|text| world.get_mut::<Text>(text))
        && text.0 != value
    {
        text.0 = value.to_owned();
        if let Some(mut accessibility) = world.get_mut::<bevy::a11y::AccessibilityNode>(parent) {
            accessibility.set_label(value.to_owned());
        }
    }
}

fn retire_children(world: &mut World, root: Entity) {
    let Some(popup) = world.get::<ds::Popup>(root).cloned() else {
        return;
    };
    if world.get::<Visibility>(popup.panel) == Some(&Visibility::Visible) {
        world.trigger(bevy::ui_widgets::RequestClose { source: root });
    }
    world.entity_mut(popup.panel).despawn_children();
}

pub(super) fn clear(world: &mut World, owner: Entity) {
    let Some(parts) = world.get::<Header>(owner).copied() else {
        return;
    };
    let Some(toolbar) = world.get::<Toolbar>(parts.0).cloned() else {
        return;
    };
    retire_children(world, toolbar.more);
    world.entity_mut(owner).remove::<MenuScope>();
    let value = world.resource::<crate::i18n::I18n>().t("player-queue");
    label(world, toolbar.selector, &value);
}

pub(super) fn refresh(world: &mut World, owner: Entity) {
    let Some(parts) = world.get::<Header>(owner).copied() else {
        return;
    };
    let Some(toolbar) = world.get::<Toolbar>(parts.0).cloned() else {
        return;
    };
    let Some(scope) = MenuScope::current(world, owner) else {
        clear(world, owner);
        return;
    };
    if world.get::<MenuScope>(owner) != Some(&scope) {
        // Retiring the old nodes prevents already queued activations from
        // resolving the same Entity as an action against another Queue/host.
        retire_children(world, toolbar.more);
        world.entity_mut(owner).insert(scope.clone());
    }
    let selected = world
        .get::<AllPlaylistsMeta>(owner)
        .unwrap()
        .queues
        .iter()
        .find(|queue| queue.id == scope.queue)
        .map(|queue| queue.name.clone())
        .unwrap_or_else(|| world.resource::<crate::i18n::I18n>().t("player-queue"));
    label(world, toolbar.selector, &selected);
}

fn render_actions(world: &mut World, owner: Entity, scope: &MenuScope, panel: Entity) {
    let shuffled = world.get::<PlaylistCurrentSort>(owner).is_some_and(|sort| {
        sort.editable_authority
            .as_ref()
            .is_some_and(|auth| auth.guard.order_mode == PlaybackOrderMode::Shuffle)
    });
    let icons = &world.resource::<ResSvgIcons>().icons;
    let options = [
        (
            Action::Sort,
            icons.arrow_down_wide_narrow(),
            if shuffled {
                "playlist-sort-unavailable-shuffle"
            } else {
                "sort-dialog-title"
            },
        ),
        (Action::Save, icons.list_music(), "player-queue-save"),
        (Action::Copy, icons.copy(), "playlist-copy-to-zone"),
        (Action::Delete, icons.trash_2(), "playlist-delete-title"),
    ];
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    for (action, icon, key) in options {
        let title = i18n.t(key);
        let binding = ActionBinding {
            owner,
            scope: scope.clone(),
            action,
        };
        let destructive = matches!(action, Action::Delete);
        if destructive {
            world.spawn((
                Node::default(),
                ClassList::new("ordinary-menu-separator"),
                Pickable::IGNORE,
                ChildOf(panel),
            ));
        }
        let icon = world.spawn(ds::button_icon(icon)).id();
        let mut item = world.spawn((ds::labelled_menu_item(title, destructive), binding, ChildOf(panel)));
        item.insert_children(0, &[icon]);
        if matches!(action, Action::Sort) {
            item.insert(Name::new("queue-sort-action"));
        }
    }
}
