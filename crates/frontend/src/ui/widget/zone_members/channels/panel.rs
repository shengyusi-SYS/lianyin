//! Retained native controls. The two tab panels are projections of one draft.
use super::dialog_surface::{Shell, node, scene, text};
use super::draft::Jack;
use super::*;
use bevy::a11y::AccessibilityNode;
use ui_widget::{CollapsibleChanged, CollapsibleContent, CollapsibleHeader, CollapsiblePanel};

#[derive(Component)]
struct Choice {
    page: Entity,
    row: usize,
    role: Role,
}
#[derive(Component)]
pub(super) struct Group {
    page: Entity,
    output: Option<usize>,
}

#[derive(Component)]
pub(super) struct Form {
    hint: Entity,
    cancel: Entity,
    save: Entity,
    caption: Entity,
    roles: Vec<RoleRow>,
    devices: Vec<(Fold, Entity)>,
    pub ports: Vec<Port>,
}
struct RoleRow {
    row: usize,
    detail: Entity,
    caption: String,
    group: Entity,
    buttons: Vec<(Role, Entity)>,
}
pub(super) struct Port {
    pub button: Entity,
    pub jack: Jack,
    caption: Entity,
    input_name: Option<String>,
}

fn source_name(i18n: &I18n, source: ChannelSource) -> String {
    i18n.t(&format!("zone-channels-{}", source.code()))
}

pub(super) fn mount(world: &mut World, shell: &Shell, draft: &Draft, labels: &[Label], i18n: &I18n) {
    let page = shell.root;
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    if let Some(mut classes) = world.get_mut::<ClassList>(page) {
        classes.add("channel-editor");
    }
    let tabs = node(world, page, "zone-detail-tabs-slot channel-tabs");
    world.entity_mut(page).insert_children(1, &[tabs]);
    let Some(bar) = scene(world, tabs, ds::tabs(i18n.t("zone-channels-title"), 0, ())) else {
        return;
    };
    world
        .entity_mut(bar)
        .insert((ui_widget::TabPanels(shell.body), ClassList::new("ly-tabs")));
    for (index, (title, icon)) in [
        ("zone-channels-roles", icons.sliders_horizontal()),
        ("zone-channels-wires", icons.link_2()),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(tab) = scene(
            world,
            bar,
            ds::tab(
                index,
                i18n.t(title),
                bsn! { @ds::svg_icon(icon) ClassList::new("icon") },
            ),
        ) {
            world.entity_mut(tab).insert(ClassList::new("ly-tab ly-tab-line"));
        }
    }
    let [roles, wiring] = [0, 1].map(|index| {
        world
            .spawn((
                ChildOf(shell.body),
                ClassList::new("channel-panel"),
                ui_widget::tab_panel(
                    index,
                    0,
                    Node {
                        flex_direction: FlexDirection::Column,
                        ..default()
                    },
                ),
            ))
            .id()
    });

    let roles = labels
        .iter()
        .enumerate()
        .filter_map(|(row, label)| role_row(world, page, roles, row, label, &icons, i18n))
        .collect();
    let hint = text(world, wiring, String::new(), "channel-hint");
    let board = node(world, wiring, "channel-board");
    let bus = node(world, board, "channel-bus");
    wires::mount(world, board, page);
    let speakers = node(world, board, "channel-devices");
    let mut ports = Vec::new();
    text(world, bus, i18n.t("zone-channels-bus"), "channel-heading");
    let stereo = node(world, bus, "channel-stereo");
    text(world, stereo, i18n.t("zone-channels-stereo"), "channel-expand-name");
    use ChannelSource::*;
    let mut sources = |world: &mut World, column, list: &[ChannelSource]| {
        for &source in list {
            let port = jack_button(
                world,
                page,
                column,
                Jack::Source(source),
                source_name(i18n, source),
                &icons,
            );
            ports.push(port);
        }
    };
    sources(world, bus, &[L, R]);
    let expanded = draft
        .outputs
        .iter()
        .filter_map(|d| d.map.as_ref())
        .flat_map(|map| map.values().flatten())
        .any(|s| !matches!(s, L | R));
    let raw = fold(
        world,
        bus,
        Group { page, output: None },
        expanded,
        i18n.t("zone-channels-original"),
        &icons,
    );
    sources(world, raw.content, &[Fl, Fr, Fc, Lfe, Sl, Sr, Bl, Br]);

    text(world, speakers, i18n.t("zone-channels-devices"), "channel-heading");
    let mut devices = Vec::with_capacity(draft.outputs.len());
    for (row, device) in draft.outputs.iter().enumerate() {
        let label = &labels[row];
        let mut name = label.name.clone();
        if labels
            .iter()
            .any(|other| other.name == label.name && other.provider != label.provider)
        {
            name.push_str(&format!(" · {}", label.provider));
        }
        if label.offline {
            name.push_str(&format!(" · {}", i18n.t("settings-audio-status-disconnected")));
        }
        let group = fold(
            world,
            speakers,
            Group {
                page,
                output: Some(row),
            },
            true,
            name.clone(),
            &icons,
        );
        if device.width == 0 && device.ports().next().is_none() {
            text(world, group.content, i18n.t("zone-channels-unknown"), "channel-hint");
        }
        for port in device.ports() {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("name", name.as_str());
            args.set("number", port.get() as i64);
            ports.push(jack_button(
                world,
                page,
                group.content,
                Jack::Input(row, port),
                i18n.t_args("zone-channels-input", &args),
                &icons,
            ));
        }
        let restore = world
            .spawn((
                ChildOf(group.content),
                ds::labelled_button(i18n.t("zone-channels-restore"), ButtonKind::Ghost, None),
                observe(
                    move |_: On<TapActivate>, mut editors: Query<(&mut Editor, &InlinePage)>| {
                        if let Ok((mut editor, actions)) = editors.get_mut(page)
                            && !actions.busy
                        {
                            editor.draft.assign(row, Role::Auto);
                        }
                    },
                ),
            ))
            .id();
        ui_widget::focus::set_flex(world, restore, device.silent(), group.button);
        devices.push((group, restore));
    }
    ds::set_flex_visible(world, shell.footer, true);
    world
        .entity_mut(shell.footer)
        .insert(ClassList::new("ly-dialog-footer zone-dialog-footer"));
    let cancel = world
        .spawn((
            ChildOf(shell.footer),
            ds::labelled_button(i18n.t("cancel"), ButtonKind::Secondary, None),
        ))
        .observe(move |_: On<TapActivate>, mut commands: Commands| commands.trigger(RequestClose { source: page }))
        .id();
    let save = world
        .spawn((
            Name::new("zone-channels-save"),
            ChildOf(shell.footer),
            ds::labelled_button_root(ButtonKind::Primary),
            Node::default(),
            AccessibilityNode(accesskit::Node::new(accesskit::Role::Button)),
            InteractionDisabled,
        ))
        .observe(
            move |_: On<TapActivate>, mut editors: Query<(&Editor, &mut InlinePage)>, mut commands: Commands| {
                if let Ok((editor, mut actions)) = editors.get_mut(page) {
                    super::save(page, editor, &mut actions, &mut commands);
                }
            },
        )
        .id();
    let caption = world.spawn((ChildOf(save), ds::button_label(String::new()))).id();
    world.entity_mut(page).insert(Form {
        hint,
        cancel,
        save,
        caption,
        roles,
        devices,
        ports,
    });
}

fn role_row(
    world: &mut World,
    page: Entity,
    parent: Entity,
    row: usize,
    label: &Label,
    icons: &SvgIconsArc,
    i18n: &I18n,
) -> Option<RoleRow> {
    let item = node(world, parent, "channel-role");
    let device = node(world, item, "channel-device");
    let speaker = icons.speaker();
    scene(world, device, bsn! { @ds::svg_icon(speaker) ClassList::new("icon") });
    let identity = node(world, device, "channel-identity");
    text(world, identity, label.name.clone(), "channel-device-name");
    let mut caption = label.provider.clone();
    if label.offline {
        caption.push_str(&format!(" · {}", i18n.t("settings-audio-status-disconnected")));
    }
    let detail = text(world, identity, caption.clone(), "channel-hint");
    let group = scene(world, item, ds::segmented(label.name.clone(), ()))?;
    world.entity_mut(group).observe(on_role);
    let mut buttons = Vec::new();
    for (role, key) in [(Role::Auto, "auto"), (Role::Left, "L"), (Role::Right, "R")] {
        let name = i18n.t(&format!("zone-channels-{key}"));
        let button = scene(
            world,
            group,
            ds::segmented_item(name.clone(), bsn! { Text(name) Pickable::IGNORE }),
        )?;
        world
            .entity_mut(button)
            .insert((Name::new(format!("zone-role-{row}-{key}")), Choice { page, row, role }));
        buttons.push((role, button));
    }
    Some(RoleRow {
        row,
        detail,
        caption,
        group,
        buttons,
    })
}

fn on_role(event: On<ValueChange<Entity>>, choices: Query<&Choice>, mut editors: Query<(&mut Editor, &InlinePage)>) {
    if let Ok(choice) = choices.get(event.value)
        && let Ok((mut editor, actions)) = editors.get_mut(choice.page)
        && !actions.busy
    {
        editor.draft.assign(choice.row, choice.role);
    }
}

struct Fold {
    content: Entity,
    title: Entity,
    button: Entity,
    label: String,
}

fn fold(world: &mut World, parent: Entity, binding: Group, expanded: bool, label: String, icons: &SvgIconsArc) -> Fold {
    let panel = node(world, parent, "channel-group");
    world.entity_mut(panel).insert((binding, CollapsiblePanel { expanded }));
    let button = world
        .spawn((
            ChildOf(panel),
            Node::default(),
            ds::button_root(ButtonKind::Ghost),
            CollapsibleHeader,
        ))
        .id();
    world
        .entity_mut(button)
        .insert(ClassList::new("button ghost channel-expand"));
    let title = text(world, button, label.clone(), "channel-expand-name");
    world.entity_mut(title).insert(Pickable::IGNORE);
    let mut a11y = accesskit::Node::new(accesskit::Role::Button);
    a11y.set_label(label.clone());
    world.entity_mut(button).insert(AccessibilityNode(a11y));
    world.spawn((
        ChildOf(button),
        ds::button_icon(icons.chevron_up()),
        ui_widget::CollapsibleChevron,
        ui_widget::CollapsibleChevronWhenClosed(Rot2::radians(std::f32::consts::PI)),
    ));
    let content = node(world, panel, "channel-ports");
    world.entity_mut(content).insert(CollapsibleContent);
    Fold {
        content,
        title,
        button,
        label,
    }
}

pub(super) fn collapsed(
    event: On<CollapsibleChanged>,
    groups: Query<&Group>,
    mut editors: Query<(&mut Editor, &InlinePage)>,
) {
    if event.expanded {
        return;
    }
    let Ok(group) = groups.get(event.entity) else { return };
    let Ok((mut editor, _)) = editors.get_mut(group.page) else {
        return;
    };
    let hidden = match editor.draft.picked {
        Some(Jack::Source(source)) => group.output.is_none() && !matches!(source, ChannelSource::L | ChannelSource::R),
        Some(Jack::Input(row, _)) => group.output == Some(row),
        None => false,
    };
    if hidden {
        editor.draft.picked = None;
    }
}

fn jack_button(
    world: &mut World,
    page: Entity,
    parent: Entity,
    jack: Jack,
    label: String,
    icons: &SvgIconsArc,
) -> Port {
    let mut a11y = accesskit::Node::new(accesskit::Role::Button);
    a11y.set_label(label.clone());
    let (name, class) = match jack {
        Jack::Source(source) => (
            format!("channel-source-{}", source.code()),
            "button ghost channel-port channel-source",
        ),
        Jack::Input(row, port) => (
            format!("channel-input-{row}-{port}"),
            "button ghost channel-port channel-input",
        ),
    };
    let button = world
        .spawn((
            Name::new(name),
            ChildOf(parent),
            ds::button_root(ButtonKind::Ghost),
            Node::default(),
            AccessibilityNode(a11y),
        ))
        .observe(
            move |_: On<TapActivate>, mut editors: Query<(&mut Editor, &InlinePage)>| {
                if let Ok((mut editor, actions)) = editors.get_mut(page)
                    && !actions.busy
                {
                    editor.draft.pick(jack);
                }
            },
        )
        .id();
    world.entity_mut(button).insert(ClassList::new(class));
    let dot = node(world, button, "channel-dot");
    world.entity_mut(dot).insert(Pickable::IGNORE);
    let input_name = if let Jack::Input(_, port) = jack {
        let number = text(world, button, port.to_string(), "channel-number");
        world.entity_mut(number).insert(Pickable::IGNORE);
        Some(label.clone())
    } else {
        None
    };
    let caption = text(world, button, label, "channel-label");
    world.entity_mut(caption).insert(Pickable::IGNORE);
    if input_name.is_none() {
        let glyph = icons.check();
        scene(
            world,
            button,
            bsn! { @ds::svg_icon(glyph) ClassList::new("channel-check") Pickable::IGNORE },
        );
    }
    Port {
        button,
        jack,
        caption,
        input_name,
    }
}

pub(super) fn sync(
    editors: Query<(Ref<Editor>, Ref<InlinePage>, &Form)>,
    cache: Option<Res<PlayerStateCache>>,
    mut texts: Query<&mut Text>,
    nodes: Query<&Node>,
    mut styles: Query<(&mut ClassList, &mut AccessibilityNode)>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    for (editor, actions, form) in &editors {
        let draft = &editor.draft;
        let edits = || draft.outputs.iter().filter(|output| output.changed());
        if editor.is_changed() || actions.is_changed() {
            let mut states = vec![(actions.back, actions.busy, None), (form.cancel, actions.busy, None)];
            for (output, (fold, restore)) in draft.outputs.iter().zip(&form.devices) {
                if let Ok(node) = nodes.get(*restore) {
                    ui_widget::focus::sync_flex(&mut commands, *restore, node, output.silent(), fold.button);
                }
                states.push((*restore, actions.busy, None));
                let title = if output.silent() {
                    format!("{} · {}", fold.label, i18n.t("zone-channels-silent"))
                } else {
                    fold.label.clone()
                };
                if let Ok(mut text) = texts.get_mut(fold.title)
                    && text.0 != title
                {
                    if let Ok((_, mut node)) = styles.get_mut(fold.button) {
                        node.set_label(title.clone());
                    }
                    text.0 = title;
                }
            }
            for role in &form.roles {
                let row = role.row;
                let value = draft.role(row);
                let mut caption = role.caption.clone();
                if value.is_none() {
                    let key = if draft.outputs[row].silent() {
                        "zone-channels-silent"
                    } else {
                        "zone-channels-custom"
                    };
                    caption.push_str(&format!(" · {}", i18n.t(key)));
                }
                if let Ok(mut text) = texts.get_mut(role.detail) {
                    text.set_if_neq(Text(caption));
                }
                states.push((role.group, actions.busy, None));
                for &(option, entity) in &role.buttons {
                    let disabled = actions.busy || (option != Role::Auto && draft.outputs[row].width == 0);
                    states.push((entity, disabled, Some(value == Some(option))));
                }
            }
            let hint = match draft.picked {
                Some(Jack::Source(source)) => {
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("source", source_name(&i18n, source));
                    i18n.t_args("zone-channels-select-input", &args)
                }
                Some(Jack::Input(..)) => i18n.t("zone-channels-select-source"),
                None => i18n.t("zone-channels-hint"),
            };
            if let Ok(mut text) = texts.get_mut(form.hint) {
                text.set_if_neq(Text(hint));
            }
            for port in &form.ports {
                let Ok((mut classes, mut node)) = styles.get_mut(port.button) else {
                    continue;
                };
                let selected = draft.picked == Some(port.jack);
                let connected = match (draft.picked, port.jack) {
                    (Some(Jack::Source(source)), Jack::Input(row, n))
                    | (Some(Jack::Input(row, n)), Jack::Source(source)) => draft.connected(row, n, source),
                    _ => false,
                };
                ds::set_class(&mut classes, "picked", selected);
                ds::set_class(&mut classes, "connected", connected);
                node.set_toggled(if selected || connected {
                    accesskit::Toggled::True
                } else {
                    accesskit::Toggled::False
                });
                let mut disabled = actions.busy;
                if let (Some(Jack::Input(row, number)), Jack::Source(_)) = (draft.picked, port.jack) {
                    disabled |= number.get() > draft.outputs[row].width && !connected;
                }
                if let (Jack::Input(row, n), Some(name)) = (port.jack, &port.input_name) {
                    let output = &draft.outputs[row];
                    let sources = output.map.as_ref().and_then(|ports| ports.get(&n));
                    let mut caption = if let Some(set) = sources {
                        set.iter()
                            .map(|&source| source_name(&i18n, source))
                            .collect::<Vec<_>>()
                            .join(&i18n.t("zone-channels-join"))
                    } else {
                        i18n.t(if output.map.is_none() {
                            "zone-channels-auto"
                        } else {
                            "zone-channels-silent"
                        })
                    };
                    if n.get() > output.width {
                        caption.push_str(&format!(" · {}", i18n.t("zone-channels-missing")));
                        disabled |= sources.is_none() || matches!(draft.picked, Some(Jack::Source(_))) && !connected;
                    }
                    ds::set_class(&mut classes, "unwired", sources.is_none());
                    node.set_label(format!("{name} {caption}"));
                    if let Ok(mut text) = texts.get_mut(port.caption) {
                        text.set_if_neq(Text(caption));
                    }
                }
                states.push((port.button, disabled, None));
            }
            states.push((form.save, actions.busy || edits().next().is_none(), None));
            commands.queue(move |world: &mut World| {
                for (entity, disabled, checked) in states {
                    ds::set_disabled(world, entity, disabled);
                    if let Some(value) = checked {
                        ds::set_checked(world, entity, value);
                    }
                }
            });
        }
        if editor.is_changed() || cache.as_ref().is_some_and(|cache| cache.is_changed()) {
            let active = cache.as_ref().and_then(|cache| {
                cache
                    .current_observed_snapshot(&editor.target)
                    .map(|snapshot| &snapshot.sync)
                    .or_else(|| cache.zone_sync_snapshot(&editor.target.zone_id))
            });
            let resync = active
                .is_some_and(|sync| sync.execution_active && edits().any(|dev| sync.participants.contains(&dev.id)));
            let label = i18n.t(if resync { "zone-channels-save-sync" } else { "save" });
            if let Ok(mut text) = texts.get_mut(form.caption)
                && text.0 != label
            {
                if let Ok((_, mut node)) = styles.get_mut(form.save) {
                    node.set_label(label.clone());
                }
                text.0 = label;
            }
        }
    }
}
