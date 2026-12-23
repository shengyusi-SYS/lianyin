use super::*;
use crate::i18n::I18n;

pub(super) fn mount(world: &mut World, root: Entity, request: &OpenPathBrowser) -> bool {
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    let file_mode = request.mode == BrowserSelectionMode::File;
    let import = request.purpose == PathBrowserPurpose::ImportMusiclist;
    let (title, description, confirm) = match &request.purpose {
        PathBrowserPurpose::ExternalLibrary { source_name, .. } => (
            i18n.t("folder-browser-title-external"),
            Some(source_name.clone()),
            i18n.t("folder-browser-select-external"),
        ),
        _ if import => (
            i18n.t("folder-browser-title-playlist"),
            Some(i18n.t("musiclist-import-directory-hint")),
            i18n.t("folder-browser-select-this-file"),
        ),
        _ if file_mode => (
            i18n.t("folder-browser-title-file"),
            None,
            i18n.t("folder-browser-select-this-file"),
        ),
        _ => (
            i18n.t("folder-browser-title"),
            None,
            i18n.t("folder-browser-select-this"),
        ),
    };

    let shell_root = match world.spawn_scene(ds::dialog_shell((), (), ())) {
        Ok(entity) => entity.id(),
        Err(error) => {
            tracing::error!(?error, "could not mount folder browser");
            return false;
        }
    };
    let shell = world
        .get::<ds::DialogShell>(shell_root)
        .expect("browser dialog slots")
        .clone();
    let dialog = world
        .spawn((
            ChildOf(root),
            Name::new("folder_browser_dialog"),
            BrowserPanel,
            ds::modal_surface(title.clone()),
            Node::default(),
            ClassList::new("dialog ly-standard-dialog ordinary-browser-dialog"),
        ))
        .id();
    world.entity_mut(shell_root).insert(ChildOf(dialog));
    world
        .entity_mut(root)
        .insert((ds::ModalParts { dialog }, ds::ModalFocusScope));
    world
        .entity_mut(shell.header)
        .insert((
            Name::new("folder_browser_header"),
            ClassList::new("ly-dialog-header ly-standard-dialog-header"),
        ))
        .with_children(|header| {
            let icon = if file_mode {
                icons.list_music()
            } else {
                icons.folder_open()
            };
            header.spawn((
                Node::default(),
                ClassList::new("ordinary-browser-mark"),
                children![ds::button_icon(icon)],
            ));
            header
                .spawn((
                    Node::default(),
                    ClassList::new("ordinary-browser-heading"),
                    children![(Text::new(title), ClassList::new("ly-dialog-title"))],
                ))
                .with_children(|heading| {
                    if let Some(description) = description {
                        heading.spawn((Text::new(description), ClassList::new("ordinary-browser-description")));
                    }
                });
            header.spawn((
                Name::new("folder_browser_close"),
                Node::default(),
                ds::icon_button_root(i18n.t("close"), ButtonKind::Ghost),
                children![ds::button_icon(icons.x())],
                observe(close),
            ));
        });
    world
        .entity_mut(shell.body)
        .insert(ClassList::new(
            "ly-dialog-body ly-standard-dialog-body ordinary-browser-body",
        ))
        .with_children(|body| {
            body.spawn((
                Name::new("folder_browser_path_bar"),
                Node::default(),
                ClassList::new("ordinary-browser-path"),
                children![
                    (
                        Name::new("folder_browser_parent"),
                        ParentDirectoryButton,
                        Node {
                            display: Display::None,
                            ..default()
                        },
                        ds::icon_button_root(i18n.t("folder-browser-parent"), ButtonKind::Ghost),
                        children![ds::button_icon(icons.chevron_left())],
                        observe(|_: On<TapActivate>, mut commands: Commands| commands.trigger(NavigateUp)),
                    ),
                    (
                        PathText,
                        Text::new(i18n.t("folder-browser-storage")),
                        ClassList::new("ordinary-browser-location")
                    ),
                ],
            ));
            body.spawn((
                EntryListContainer,
                Name::new("folder_browser_list"),
                Node::default(),
                ClassList::new("ordinary-browser-list"),
            ));
        });
    world
        .entity_mut(shell.footer)
        .insert((
            Name::new("folder_browser_footer"),
            ClassList::new("ly-dialog-footer ly-standard-dialog-footer ordinary-browser-footer"),
        ))
        .with_children(|footer| {
            if file_mode {
                footer.spawn((
                    SelectedFileSummaryText,
                    Text::default(),
                    ClassList::new("ordinary-browser-selection"),
                    Visibility::Hidden,
                ));
            }
            footer.spawn((
                Name::new("folder_browser_cancel"),
                ds::labelled_button(i18n.t("cancel"), ButtonKind::Ghost, None),
                observe(close),
            ));
            if import {
                footer.spawn((
                    ds::labelled_button(i18n.t("musiclist-import-directory"), ButtonKind::Secondary, None),
                    ImportDirectoryButton,
                    InteractionDisabled,
                    observe(on_import_directory),
                ));
            }
            footer.spawn((
                Name::new("folder_browser_confirm"),
                ds::labelled_button(confirm, ButtonKind::Primary, None),
                ConfirmSelectionButton,
                InteractionDisabled,
                observe(on_confirm_selection),
            ));
        });
    true
}

fn close(_: On<TapActivate>, mut commands: Commands) {
    commands.trigger(CloseFolderBrowser);
}

pub(super) fn row_root() -> impl Bundle {
    let (button, hover, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("ordinary-browser-row");
    (button, hover, tab, classes, Name::new("folder_browser_row"))
}

fn row_copy() -> impl Bundle {
    (
        Node::default(),
        ClassList::new("ordinary-browser-row-copy"),
        Pickable::IGNORE,
    )
}

fn row_tail(display: Display) -> impl Bundle {
    (Node { display, ..default() }, ClassList::new("ordinary-browser-tail"))
}

pub(super) fn spawn_entry_parts(commands: &mut Commands, row: Entity) -> FolderEntryParts {
    let icon = commands.spawn((ChildOf(row), ds::button_icon(UiSvg::default()))).id();
    let copy = commands.spawn((ChildOf(row), row_copy())).id();
    let label = commands.spawn((ChildOf(copy), ds::button_label(String::new()))).id();
    let tail = commands.spawn((ChildOf(row), row_tail(Display::None))).id();
    let tail_icon = commands.spawn((ChildOf(tail), ds::button_icon(UiSvg::default()))).id();
    FolderEntryParts {
        icon,
        label,
        tail,
        tail_icon,
    }
}

pub(super) fn row_content(
    icon: UiSvg,
    name: String,
    description: Option<String>,
    tail: Option<UiSvg>,
) -> impl bevy::ecs::spawn::SpawnableList<ChildOf> {
    SpawnWith(move |row: &mut ChildSpawner| {
        row.spawn(ds::button_icon(icon));
        row.spawn(row_copy()).with_children(|copy| {
            copy.spawn(ds::button_label(name));
            if let Some(description) = description {
                copy.spawn((
                    Text::new(description),
                    ClassList::new("ordinary-browser-description"),
                    Pickable::IGNORE,
                ));
            }
        });
        if let Some(tail) = tail {
            row.spawn((row_tail(Display::Flex), children![ds::button_icon(tail)]));
        }
    })
}
/// Size against the visible shell and let the inner list own scrolling. A short
/// directory sizes the dialog just like a small list of storage locations.
pub(super) fn replace_list(world: &mut World, host: Entity, rows: usize, note: Option<String>) -> Option<Entity> {
    let row_extent = rows as f32 * ITEM_HEIGHT + rows.saturating_sub(1) as f32 * ITEM_GAP;
    world.entity_mut(host).despawn_children();
    let host_height = if note.is_some() {
        Val::Auto
    } else {
        Val::Px(row_extent + 20.0)
    };
    world.entity_mut(host).get_mut::<Node>().expect("browser list").height = host_height;
    let list = (rows > 0).then(|| {
        let height = if note.is_some() {
            Val::Px(row_extent)
        } else {
            Val::Percent(100.0)
        };
        let list = world
            .spawn((
                ChildOf(host),
                Name::new("folder_browser_viewport"),
                Node {
                    width: Val::Percent(100.0),
                    height,
                    min_height: Val::ZERO,
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(ITEM_GAP),
                    overflow: Overflow::scroll_y(),
                    ..default()
                },
                ui_widget::EnhancedScroll,
                ScrollPosition::default(),
            ))
            .id();
        world.spawn((ChildOf(host), ui_widget::scrollbar(list)));
        list
    });
    if let Some(note) = note {
        world.spawn((
            ChildOf(host),
            Name::new("folder_browser_note"),
            Text::new(note),
            Node {
                margin: UiRect::top(if list.is_some() { Val::Px(ITEM_GAP) } else { Val::ZERO }),
                flex_shrink: 0.0,
                ..default()
            },
            ClassList::new("ordinary-browser-note"),
        ));
    }
    list
}
