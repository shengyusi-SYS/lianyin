//! One result viewport per provider. Loading is a sibling, so typing hides the
//! previous controls from input and Tab navigation without destroying their pool.
use super::*;

#[derive(Component)]
struct SearchResultsHost;

#[derive(PartialEq, Eq)]
enum Panel {
    Loading,
    Provider(Option<String>),
}

pub(super) fn viewport() -> Node {
    Node {
        width: Val::Percent(100.0),
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: Val::Percent(0.0),
        min_height: Val::ZERO,
        align_items: AlignItems::Center,
        justify_content: JustifyContent::Center,
        overflow: Overflow::hidden(),
        ..default()
    }
}

pub(super) fn mount(world: &mut World, workspace: Entity) {
    world.spawn((
        ChildOf(workspace),
        SearchResultsHost,
        viewport(),
        bevy_flair::prelude::ClassList::new("home-search-results"),
    ));
}

pub(super) fn host(world: &World, page: Entity) -> Option<Entity> {
    world
        .get::<Children>(world.get::<SearchBody>(page)?.0)?
        .iter()
        .find(|entity| world.get::<SearchResultsHost>(*entity).is_some())
}

/// Read the panel's display state synchronously, before layout/visibility propagation.
pub(super) fn current(world: &World, page: Entity) -> Option<Entity> {
    ui_widget::retained::rows::<CompletedSearch>(world, host(world, page)?)
        .find_map(|(panel, _)| ui_widget::focus::is_displayed(world, panel).then_some(panel))
}

pub(super) fn prune(world: &mut World, page: Entity, state: &SearchState) {
    if let Some(host) = host(world, page) {
        ui_widget::prune_retained_sections(
            world,
            host,
            |key: &Panel| match key {
                Panel::Provider(Some(endpoint)) => state.discovered_clients.iter().any(|(id, _)| id == endpoint),
                _ => true,
            },
            host,
        );
    }
}

fn show(world: &mut World, host: Entity, key: Panel) -> Entity {
    let loading = key == Panel::Loading;
    let (section, created) = ui_widget::show_retained_section(world, host, key, host);
    if created {
        world.entity_mut(section).insert(viewport());
        if loading {
            let text = world.resource::<crate::i18n::I18n>().t("search-loading");
            world.entity_mut(section).with_child((
                SearchLoadingContent,
                Text::new(text),
                ui_widget::ui_text_font(14.),
                ThemeTextColor(tokens::TEXT_MUTED),
            ));
        }
    }
    section
}

pub(super) fn show_results(world: &mut World, page: Entity, endpoint: Option<String>) -> Option<Entity> {
    let host = host(world, page)?;
    Some(show(world, host, Panel::Provider(endpoint)))
}

pub(super) fn show_pending(world: &mut World, page: Entity) {
    let (Some(host), Some(state)) = (host(world, page), world.get::<SearchState>(page)) else {
        return;
    };
    let key = Panel::Provider(search_endpoint_id_from_state(state));
    if let Some(reason) = state.blocked_source() {
        let container = show(world, host, key);
        search_results::show_unavailable(world, container, reason);
    } else if let Some(cached) =
        ui_widget::find_retained_section(world, host, &key).and_then(|entity| world.get::<CompletedSearch>(entity))
        && cached.query.same_query(&search_request_snapshot(page, state))
    {
        let container = show(world, host, key);
        search_results::refresh_empty_hint(world, page, container);
    } else {
        show(world, host, Panel::Loading);
    }
}
