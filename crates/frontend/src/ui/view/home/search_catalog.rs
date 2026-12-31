//! Search controls and the selected provider's catalog read availability.
use super::*;
use bevy::ui::Checked;
use bevy::ui_widgets::ValueChange;
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::invoke::RemoteBrowseAvailability;

#[derive(Component)]
pub(super) struct TargetTabs {
    pub page: Entity,
    pub exact: Entity,
}

pub(super) fn mount(world: &mut World, parent: Entity, page: Entity, state: &SearchState, i18n: &crate::i18n::I18n) {
    let row = world
        .spawn((
            ChildOf(parent),
            ClassList::new("home-search-width home-search-inset search-kinds"),
            Node {
                align_items: AlignItems::Center,
                flex_shrink: 0.,
                column_gap: px(6.),
                ..default()
            },
        ))
        .id();
    let labels = ["search-target-music", "search-target-album", "search-target-artist"].map(|key| i18n.t(key));
    let active = match state.target {
        SearchTarget::Music => 0,
        SearchTarget::Album => 1,
        SearchTarget::Artist => 2,
    };
    let tabs = world
        .spawn((
            ChildOf(row),
            compact_tab_bar(&labels.each_ref().map(String::as_str), active),
        ))
        .id();
    let exact = world
        .spawn((
            ChildOf(row),
            ui_widget::checkbox(
                (ClassList::new("search-exact"), observe(toggle_exact)),
                Spawn((Text::new(i18n.t("search-exact-label")), Pickable::IGNORE)),
            ),
        ))
        .id();
    if state.target != SearchTarget::Music {
        ui_widget::focus::set_flex(world, exact, false, tabs);
    } else if state.match_mode == SearchMatchMode::Exact {
        world.entity_mut(exact).insert(Checked);
    }
    world.entity_mut(tabs).insert(TargetTabs { page, exact });
}

fn toggle_exact(
    event: On<ValueChange<bool>>,
    mut commands: Commands,
    mut states: Query<(Entity, &mut SearchState, &mut SearchDebounceTimer)>,
    tabs: Query<&TargetTabs>,
) {
    let exact = event.event_target();
    let Some(owner) = tabs.iter().find(|tabs| tabs.exact == exact) else {
        return;
    };
    let Ok((page, mut state, mut timer)) = states.get_mut(owner.page) else {
        return;
    };
    if !state.is_searching || state.target != SearchTarget::Music {
        return;
    }
    state.match_mode = if event.value {
        commands.entity(exact).insert(Checked);
        SearchMatchMode::Exact
    } else {
        commands.entity(exact).remove::<Checked>();
        SearchMatchMode::Fuzzy
    };
    state.generation += 1;
    timer.clear();
    queue_search_loading(&mut commands, page);
    queue_search_task(&mut commands, search_request_snapshot(page, &state));
}

fn preferred_endpoint(world: &World) -> Option<String> {
    let current = world.get_resource::<PageNavigationState>()?.current()?;
    match current.route_id.as_str() {
        R_LIBRARY => crate::ui::view::library::peer_view(current.params.raw("view")).map(str::to_owned),
        R_MUSICLISTS => crate::ui::view::musiclists::remote_endpoint(world),
        R_MUSICLIST_DETAIL => world
            .get::<crate::ui::view::musiclist::RemoteMusiclistDetailAvailability>(current.instance()?)
            .map(|source| source.endpoint_id.clone()),
        R_LIBRARY_DETAIL | R_ALBUM_DETAIL | R_ARTIST_DETAIL => current
            .params
            .raw("endpoint_id")
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Unavailable {
    Offline,
    Denied,
}

pub(super) fn initialize(world: &World, state: &mut SearchState, i18n: &crate::i18n::I18n) {
    state.unavailable = None;
    if let Some(endpoint) = preferred_endpoint(world) {
        state
            .discovered_clients
            .push((endpoint, i18n.t("search-shared-device")));
        state.active_tab = state.discovered_clients.len();
    }
    if let Some(clients) = crate::emit_handler::current_discovered_clients(world) {
        let by_id: std::collections::BTreeMap<_, _> = clients.iter().map(|c| (&c.endpoint_id, c)).collect();
        update_sources(state, by_id.values().copied());
    }
}

pub(super) fn update_sources<'a>(
    state: &mut SearchState,
    clients: impl Iterator<Item = &'a DiscoveredClientInfo>,
) -> bool {
    let selected = state
        .active_tab
        .checked_sub(1)
        .and_then(|index| state.discovered_clients.get(index))
        .cloned();
    let mut sources = Vec::new();
    let mut unavailable = None;
    for client in clients {
        let selected_client = selected.as_ref().is_some_and(|(id, _)| id == &client.endpoint_id);
        let retained = state.discovered_clients.iter().any(|(id, _)| id == &client.endpoint_id);
        if !crate::ui::view::browse_refresh::retain_source(client, retained) {
            if !selected_client {
                continue;
            }
            unavailable = Some(if client.browse_availability == RemoteBrowseAvailability::Offline {
                Unavailable::Offline
            } else {
                Unavailable::Denied
            });
        }
        let name = if client.nickname.is_empty() {
            &client.display_name
        } else {
            &client.nickname
        };
        sources.push((client.endpoint_id.clone(), name.clone()));
    }
    let active_tab = if let Some((endpoint, name)) = selected {
        sources.iter().position(|(id, _)| id == &endpoint).map_or_else(
            || {
                sources.push((endpoint, name));
                unavailable = Some(Unavailable::Offline);
                sources.len()
            },
            |index| index + 1,
        )
    } else {
        0
    };
    let unavailable = unavailable.map(|reason| (active_tab, reason));
    if state.discovered_clients == sources && state.unavailable == unavailable && state.active_tab == active_tab {
        return false;
    }
    state.active_tab = active_tab;
    state.discovered_clients = sources;
    state.unavailable = unavailable;
    true
}
