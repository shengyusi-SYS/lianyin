//! Global catalog search is a task dialog. Its requests end with the dialog owner.
use super::*;
use bevy::input_focus::{FocusCause, InputFocus};
use bevy_flair::prelude::ClassList;
use ui_widget::design_system as ds;

#[derive(Component)]
pub(super) struct SearchBody(pub Entity);

#[derive(Component)]
pub(crate) struct SearchDialog {
    route: String,
    params: PageArgs,
    depth: usize,
    return_to: Option<Entity>,
}

#[derive(Component)]
pub(super) struct HomeSearchInput {
    pub page: Entity,
    pub clear: Entity,
}

#[derive(Component)]
pub(crate) struct SearchHint;

pub(crate) fn trigger(icons: &SvgIconsArc, label: String) -> impl Bundle + use<> {
    let (button, hover, tab, _, accessibility) = ds::icon_button_root(label.clone(), ds::ButtonKind::Ghost);
    (
        Name::new("home-search-open"),
        button,
        hover,
        tab,
        accessibility,
        crate::ui::layout::ShellGlassPane::Navigation,
        ClassList::new("shell-search"),
        Node::default(),
        children![
            (
                icons.search(),
                ClassList::new("shell-search-icon"),
                Node::default(),
                TextColor::default(),
                Pickable::IGNORE
            ),
            (
                ui_widget::flex_text_clip_node(),
                Pickable::IGNORE,
                children![
                    (
                        Text::new(label),
                        TextLayout::no_wrap(),
                        SearchHint,
                        ClassList::new("shell-search-label"),
                        Pickable::IGNORE
                    ),
                    (
                        Text::new(if cfg!(any(target_os = "ios", target_os = "android")) {
                            ""
                        } else if cfg!(target_os = "macos") {
                            "⌘ K"
                        } else {
                            "Ctrl K"
                        }),
                        TextLayout::no_wrap(),
                        SearchHint,
                        ClassList::new("shell-key"),
                        Pickable::IGNORE
                    )
                ]
            )
        ],
        observe(|_: On<TapActivate>, mut commands: Commands| commands.queue(open)),
    )
}

pub(super) fn shortcut(keys: Option<Res<ButtonInput<KeyCode>>>, mut commands: Commands) {
    let Some(keys) = keys else { return };
    if keys.just_pressed(KeyCode::KeyK)
        && keys.any_pressed([
            KeyCode::ControlLeft,
            KeyCode::ControlRight,
            KeyCode::SuperLeft,
            KeyCode::SuperRight,
        ])
        && !keys.any_pressed([
            KeyCode::AltLeft,
            KeyCode::AltRight,
            KeyCode::ShiftLeft,
            KeyCode::ShiftRight,
        ])
    {
        commands.queue(open);
    }
}

fn open(world: &mut World) {
    let navigation = world.resource::<PageNavigationState>();
    let Some(origin) = navigation.current().filter(|frame| frame.route_id != R_PLAYER) else {
        return;
    };
    if navigation.has_pending() {
        return;
    }
    let dialog = SearchDialog {
        route: origin.route_id.clone(),
        params: origin.params.clone(),
        depth: navigation.depth(),
        return_to: None,
    };
    if world
        .get_resource::<ds::OpenOverlays>()
        .and_then(ds::OpenOverlays::top)
        .is_some()
        || world
            .query_filtered::<Option<&Visibility>, With<ui_widget::DialogOverlay>>()
            .iter(world)
            .any(|visibility| visibility != Some(&Visibility::Hidden))
        || world
            .get_resource::<InputFocus>()
            .and_then(|focus| focus.get())
            .and_then(|input| world.get::<bevy::text::EditableText>(input))
            .is_some_and(|text| text.is_composing())
    {
        return;
    }
    let Ok(layer) = world
        .query_filtered::<Entity, With<crate::ui::popup::PopupLayer>>()
        .single(world)
    else {
        return;
    };
    // A new search from a nested detail replaces the suspended search.
    if let Ok(previous) = world.query_filtered::<Entity, With<SearchDialog>>().single(world) {
        world.entity_mut(previous).despawn();
    }
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let root = world
        .spawn((
            ChildOf(layer),
            ui_widget::dialog_overlay_bundle(),
            ui_widget::TaskDialogSurface,
            dialog,
            SearchState::default(),
            SearchDebounceTimer::default(),
            CatalogQueryState::default(),
            crate::ui::catalog_source::MusicView::Personal,
            ClassList::new("ly-standard-dialog-overlay"),
        ))
        .id();
    let page = root;
    let panel = world
        .spawn((
            ChildOf(root),
            ui_widget::task_dialog_panel_bundle(800., 720.),
            ClassList::new("ly-standard-dialog"),
        ))
        .id();
    let header = world
        .spawn((ChildOf(panel), Node::default(), ClassList::new("home-search-header")))
        .id();
    let field = world
        .spawn((
            ChildOf(header),
            Node {
                flex_grow: 1.,
                flex_basis: Val::ZERO,
                min_width: Val::ZERO,
                ..default()
            },
        ))
        .id();
    let input = world
        .spawn((
            ChildOf(field),
            ds::search_field(
                ui_widget::TextInputProps {
                    placeholder: i18n.t("home-search-placeholder"),
                    ..crate::ui::widget::user_text_input::search()
                },
                icons.search(),
            ),
        ))
        .id();
    let clear = world
        .spawn((
            ChildOf(field),
            ds::icon_button_root(i18n.t("button-clear"), ds::ButtonKind::Ghost),
            Node {
                position_type: PositionType::Absolute,
                right: Val::ZERO,
                display: Display::None,
                ..default()
            },
            children![ds::button_icon(icons.x())],
            observe(
                move |_: On<TapActivate>, mut inputs: Query<&mut TextInputValue>, mut focus: ResMut<InputFocus>| {
                    if let Ok(mut value) = inputs.get_mut(input) {
                        value.0.clear();
                        focus.set(input, FocusCause::Pressed);
                    }
                },
            ),
        ))
        .id();
    world.entity_mut(input).insert(HomeSearchInput { page, clear });
    world.spawn((
        ChildOf(header),
        ds::labelled_button(i18n.t("cancel"), ds::ButtonKind::Ghost, None),
        observe(move |_: On<TapActivate>, mut commands: Commands| {
            commands.trigger(ui_widget::RequestDialogClose { entity: root });
        }),
    ));
    world.entity_mut(root).observe(navigate_results).insert((
        ds::ModalFocusScope,
        ds::ModalParts { dialog: panel },
        ds::ModalInitialFocus(input),
    ));
    let body = world.spawn((ChildOf(panel), search_results_node())).id();
    world.entity_mut(page).insert(SearchBody(body));
    show_hint(world, body);
}

pub(super) fn show_hint(world: &mut World, body: Entity) {
    let hint = world.resource::<crate::i18n::I18n>().t("search-placeholder");
    world.entity_mut(body).despawn_children().with_child((
        Text::new(hint),
        ui_widget::ui_text_font(14.),
        ThemeTextColor(tokens::TEXT_MUTED),
        Node {
            padding: UiRect::horizontal(px(16)),
            ..default()
        },
    ));
}

/// Called only after the router accepted the detail link. Retain the actual
/// result pool and scroll viewport, rather than issuing a second search.
pub(crate) fn retain_for_detail(world: &mut World, card: Entity) {
    let owner = world
        .query::<&ChildOf>()
        .query(world)
        .iter_ancestors(card)
        .find(|&entity| world.get::<SearchDialog>(entity).is_some());
    if let Some(root) = owner
        && let Some(mut dialog) = world.get_mut::<SearchDialog>(root)
    {
        dialog.return_to = Some(card);
    }
}

pub(super) fn close_on_navigation(
    navigation: Res<PageNavigationState>,
    mut dialogs: Query<(Entity, &mut SearchDialog, &mut Visibility, &ds::ModalInitialFocus)>,
    mut focus: Option<ResMut<InputFocus>>,
    entities: Query<Entity>,
    mut commands: Commands,
) {
    if !navigation.is_changed() || navigation.has_pending() {
        return;
    }
    let Some(frame) = navigation.current() else { return };
    for (root, mut dialog, mut visibility, initial) in &mut dialogs {
        if dialog.return_to.is_some() && navigation.depth() > dialog.depth {
            visibility.set_if_neq(Visibility::Hidden);
        } else if navigation.depth() == dialog.depth && frame.route_id == dialog.route && frame.params == dialog.params
        {
            if *visibility == Visibility::Hidden {
                *visibility = Visibility::Inherited;
                if let Some(focus) = focus.as_deref_mut() {
                    let item = dialog
                        .return_to
                        .take()
                        .filter(|id| entities.contains(*id))
                        .unwrap_or(initial.0);
                    focus.set(item, FocusCause::Navigated);
                }
            }
        } else {
            commands.trigger(ui_widget::RequestDialogClose { entity: root });
        }
    }
}

fn navigate_results(
    mut event: On<bevy::input_focus::FocusedInput<bevy::input::keyboard::KeyboardInput>>,
    fields: Query<&HomeSearchInput>,
    inputs: Query<&bevy::text::EditableText>,
    mut commands: Commands,
) {
    use crate::ui::widget::pooled_card_grid::{PooledCardClickPolicy, PooledCardItem};
    use bevy::input::ButtonState;
    let key = event.input.key_code;
    let focused = event.focused_entity;
    let submit = matches!(key, KeyCode::Enter | KeyCode::NumpadEnter);
    if event.input.state != ButtonState::Pressed
        || (!submit && !matches!(key, KeyCode::ArrowDown | KeyCode::ArrowUp))
        || (submit && (!fields.contains(focused) || event.input.repeat))
        || inputs.get(focused).is_ok_and(|editor| editor.is_composing())
    {
        return;
    }
    let Ok(data) = fields.single() else { return };
    let owner = data.page;
    event.propagate(false);
    commands.queue(move |world: &mut World| {
        let Some(initial) = world.get::<ds::ModalInitialFocus>(owner).map(|i| i.0) else {
            return;
        };
        let mut rows: Vec<_> = world
            .query::<&Children>()
            .query(world)
            .iter_descendants(owner)
            .filter_map(|entity| {
                if world.get::<InteractionDisabled>(entity).is_some()
                    || world
                        .get::<PooledCardClickPolicy>(entity)
                        .is_some_and(|policy| policy.disabled)
                    || world.get::<InheritedVisibility>(entity).is_some_and(|vis| !vis.get())
                    || world
                        .get::<Node>(entity)
                        .is_some_and(|node| node.display == Display::None)
                {
                    return None;
                }
                let index = world
                    .get::<ui_widget::PooledListItem>(entity)
                    .and_then(|item| item.data_index)
                    .or_else(|| world.get::<PooledCardItem>(entity).and_then(|card| card.data_index))?;
                Some((index, entity))
            })
            .collect();
        if rows.is_empty() {
            return;
        }
        rows.sort_unstable_by_key(|row| row.0);
        if submit {
            world.trigger(TapActivate { entity: rows[0].1 });
            return;
        }
        let position = rows.iter().position(|row| row.1 == focused);
        let target = match (position, key) {
            (None, KeyCode::ArrowDown) if focused == initial => rows[0].1,
            (Some(0), KeyCode::ArrowUp) => initial,
            (Some(index), KeyCode::ArrowUp) => rows[index - 1].1,
            (Some(index), _) => rows[(index + 1).min(rows.len() - 1)].1,
            _ => return,
        };
        world.resource_mut::<InputFocus>().set(target, FocusCause::Navigated);
    });
}

pub(super) fn reset(state: &mut SearchState, timer: &mut SearchDebounceTimer) {
    timer.clear();
    state.generation += 1;
    state.is_searching = false;
    state.keyword.clear();
    state.active_tab = 0;
    state.discovered_clients.clear();
    state.match_mode = SearchMatchMode::Fuzzy;
    state.target = SearchTarget::Music;
}
