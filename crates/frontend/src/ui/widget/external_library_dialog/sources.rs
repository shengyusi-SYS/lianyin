//! Local source selection; WebDAV delegates navigation to the existing picker.
use super::*;
use crate::ui::widget::folder_browser::{BrowserSelected, OpenPathBrowser, PathBrowserPurpose};
use bevy::ui_widgets::Activate;
use lianyin_share::structs::filesystem::BrowserSelectionMode;

#[derive(Event, Clone)]
pub(super) struct OpenExternalScope {
    pub source: ExternalSourceSummary,
    pub opener: Entity,
}
#[derive(Component)]
struct SourceList {
    retention_hint: Entity,
    opener: Entity,
    focus_source: Option<String>,
    server_icon: bevy_resvg::prelude::UiSvg,
}
#[derive(Component, Clone)]
struct SourceChoice {
    owner: Entity,
    source: ExternalSourceSummary,
}

#[derive(Component)]
pub(super) struct ScopeForm {
    pub modal: Entity,
    source: ExternalSourceSummary,
    selected: Option<ExternalSourceScope>,
    pub busy: bool,
}
#[derive(Component)]
struct ScopeList(Entity);
#[derive(Component, Clone)]
struct ScopeChoice {
    owner: Entity,
    value: ExternalSourceScope,
}
#[derive(Component)]
struct ScopeSubmit(Entity);

#[derive(Component)]
pub(super) struct ReturnToSourceChooser(pub(super) Entity, pub(super) SourceFocus);

#[derive(Component)]
pub(in crate::ui::widget) struct SourceChooserOpener;

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ui::widget) enum SourceFocus {
    Saved(String),
    Server(ExternalSourceKind),
    Folder(bool),
    Cue,
}

#[derive(Component)]
struct ResumeSource(SourceFocus);

pub(in crate::ui::widget) fn resume(world: &mut World, opener: Entity, source: SourceFocus) {
    if let Ok(mut entity) = world.get_entity_mut(opener) {
        entity.insert(ResumeSource(source));
        world.trigger(ChooseLibrarySource { owner: opener });
    }
}

pub(super) fn install(app: &mut App) {
    app.add_observer(load_sources)
        .add_observer(open_scope)
        .add_observer(load_scopes)
        .add_observer(external_folder_selected)
        .add_observer(super::cue::selected);
}

pub(super) fn choose(
    event: On<ChooseLibrarySource>,
    mut commands: Commands,
    popups: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
) {
    let Ok(popup) = popups.single() else { return };
    let origin = event.owner;
    let i18n = i18n.clone();
    let close = icons.icons.x();
    let folder = icons.icons.folder();
    let cue = icons.icons.list_music();
    let arrow = icons.icons.chevron_right();
    let server = icons.icons.server();
    #[cfg(not(target_os = "ios"))]
    let mount_icon = icons.icons.folder_tree();
    let webdav_icon = icons.icons.cloud();
    let navidrome_icon = icons.icons.library_big();
    #[cfg(target_os = "ios")]
    let upload = icons.icons.upload();
    commands.queue(move |world: &mut World| {
        let Ok(mut opener) = world.get_entity_mut(origin) else {
            return;
        };
        opener.insert(SourceChooserOpener);
        let restore = opener.get::<ResumeSource>().map(|value| value.0.clone());
        let focus_source = match &restore {
            Some(SourceFocus::Saved(id)) => Some(id.clone()),
            _ => None,
        };
        let description =
            crate::ui::view::library::showing_sharing(world).then(|| i18n.t("external-source-local-destination"));
        let Some((_, panel, shell)) = mount_source_dialog(
            world,
            popup,
            "external-source-chooser",
            origin,
            (i18n.t("external-source-add"), description),
            Some((i18n.t("close"), close)),
        ) else {
            return;
        };
        world.entity_mut(origin).remove::<ResumeSource>();
        world
            .entity_mut(panel)
            .insert(ClassList::new("dialog ly-standard-dialog ly-choice-list"));
        world.entity_mut(shell.body).observe(ds::choice_navigation);
        world.entity_mut(shell.footer).insert(Node {
            display: Display::None,
            ..default()
        });
        let choices = world.spawn((ChildOf(shell.body), ds::choice_group())).id();
        world.entity_mut(choices).with_children(|body| {
            #[cfg(target_os = "ios")]
            {
                let mut option = body.spawn(source_option(
                    i18n.t("ios-import-files"),
                    i18n.t("ios-import-copy-hint"),
                    upload,
                    arrow.clone(),
                    observe(move |event: On<TapActivate>, mut commands: Commands| {
                        let owner = event.entity;
                        commands.queue(move |world: &mut World| {
                            dismiss_owned(world, owner);
                            world.trigger(crate::ui::view::content_actions::RequestImportAudio { owner: origin });
                        });
                    }),
                ));
                if restore.is_none() {
                    option.insert(AutoFocus);
                }
            }
            for (network_mount, label, hint, icon) in [
                (false, "external-source-folder", "external-source-folder-hint", folder),
                #[cfg(not(target_os = "ios"))]
                (
                    true,
                    "external-source-network-folder",
                    "external-source-network-folder-hint",
                    mount_icon,
                ),
            ] {
                let mut option = body.spawn(source_option(
                    i18n.t(label),
                    i18n.t(hint),
                    icon,
                    arrow.clone(),
                    observe(move |event: On<TapActivate>, mut commands: Commands| {
                        let owner = event.entity;
                        commands.queue(move |world: &mut World| {
                            dismiss_owned(world, owner);
                            world.trigger(crate::ui::view::content_actions::RequestAddLibrary {
                                owner: origin,
                                network_mount,
                            });
                        });
                    }),
                ));
                if restore == Some(SourceFocus::Folder(network_mount))
                    || (!cfg!(target_os = "ios") && !network_mount && restore.is_none())
                {
                    option.insert(AutoFocus);
                }
            }
        });
        let retention_hint = world
            .spawn((
                Text::default(),
                Node {
                    display: Display::None,
                    ..default()
                },
                TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                ClassList::new("ordinary-source-platform-hint"),
            ))
            .id();
        world.spawn((
            ChildOf(shell.body),
            Node::default(),
            ClassList::new("ordinary-source-saved"),
            SourceList {
                retention_hint,
                opener: origin,
                focus_source,
                server_icon: server,
            },
            children![(
                Text::new(i18n.t("loading")),
                ClassList::new("ordinary-source-description")
            )],
        ));
        let servers = world.spawn((ChildOf(shell.body), ds::choice_group())).id();
        let heading = world
            .spawn((
                ChildOf(servers),
                Node::default(),
                ClassList::new("ly-choice-heading ordinary-source-servers"),
                children![(
                    Text::new(i18n.t("external-source-servers")),
                    ClassList::new("ordinary-source-server-title")
                )],
            ))
            .id();
        world.entity_mut(heading).add_child(retention_hint);
        world.entity_mut(servers).with_children(|body| {
            for (label, hint, kind, icon) in [
                (
                    "external-source-webdav",
                    "external-source-webdav-hint",
                    ExternalSourceKind::WebDav,
                    webdav_icon,
                ),
                (
                    "external-source-navidrome",
                    "external-source-navidrome-hint",
                    ExternalSourceKind::Navidrome,
                    navidrome_icon,
                ),
            ] {
                let mut option = body.spawn(source_option(
                    i18n.t(label),
                    i18n.t(hint),
                    icon,
                    arrow.clone(),
                    observe(move |event: On<TapActivate>, mut commands: Commands| {
                        let owner = event.entity;
                        commands.queue(move |world: &mut World| {
                            dismiss_owned(world, owner);
                            world.trigger(OpenExternalLibrary {
                                opener: origin,
                                kind,
                                auth_root: None,
                            });
                        });
                    }),
                ));
                if restore == Some(SourceFocus::Server(kind)) {
                    option.insert(AutoFocus);
                }
            }
        });
        world
            .spawn((ChildOf(shell.body), ds::choice_group()))
            .with_children(|body| {
                body.spawn((
                    Text::new(i18n.t("library-import-cue-confirm")),
                    ClassList::new("ly-choice-heading"),
                ));
                let mut option = body.spawn(source_option(
                    i18n.t("library-import-cue"),
                    i18n.t("library-import-cue-hint"),
                    cue,
                    arrow.clone(),
                    observe(move |event: On<TapActivate>, mut commands: Commands| {
                        let owner = event.entity;
                        commands.queue(move |world: &mut World| {
                            dismiss_owned(world, owner);
                            world.trigger(OpenPathBrowser {
                                purpose: PathBrowserPurpose::ImportCue { opener: origin },
                                mode: BrowserSelectionMode::File,
                                filter: Some(lianyin_share::structs::filesystem::BrowserFilter {
                                    allowed_extensions: vec!["cue".into()],
                                }),
                            });
                        });
                    }),
                ));
                if restore == Some(SourceFocus::Cue) {
                    option.insert(AutoFocus);
                }
            });
    });
}

fn source_option<B: Bundle>(
    label: String,
    hint: String,
    icon: bevy_resvg::prelude::UiSvg,
    arrow: bevy_resvg::prelude::UiSvg,
    action: B,
) -> impl Bundle {
    (
        ds::choice_button(),
        children![
            ds::choice_icon(icon),
            ds::choice_copy(label, hint),
            ds::button_icon(arrow)
        ],
        action,
    )
}

fn load_sources(event: On<Add<SourceList>>, mut commands: Commands) {
    request_sources(&mut commands, event.entity);
}

fn request_sources(commands: &mut Commands, owner: Entity) {
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.get_external_sources().await;
        let retention = ivk.get_network_audio_retention().await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(saved) = world.get::<SourceList>(owner) else {
                return;
            };
            let focus_source = saved.focus_source.clone();
            let icon = saved.server_icon.clone();
            let hint = saved.retention_hint;
            let i18n = world.resource::<I18n>().clone();
            if let Ok(policy) = retention {
                use crate::ui::widget::audio_retention;
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("value", audio_retention::label(&i18n, policy.effective()));
                let label = i18n.t_args("audio-retention-services", &args);
                let note = audio_retention::hint(&i18n, policy);
                if let Some(mut text) = world.get_mut::<Text>(hint) {
                    text.0 = if note.is_empty() {
                        label
                    } else {
                        format!("{label}\n{note}")
                    };
                }
                if let Some(mut node) = world.get_mut::<Node>(hint) {
                    node.display = Display::Flex;
                }
            }
            let mut container = world.entity_mut(owner);
            container.despawn_children();
            match result {
                Ok(sources) => {
                    if sources.is_empty() {
                        container.insert(Node {
                            display: Display::None,
                            ..default()
                        });
                        return;
                    }
                    container.with_children(|body| {
                    body.spawn(ds::choice_group()).with_children(|list| {
                        list.spawn((
                            Text::new(i18n.t("external-source-connected")),
                            ClassList::new("ly-choice-heading"),
                        ));
                        for source in sources {
                            let kind = match source.kind {
                                ExternalSourceKind::WebDav => "WebDAV",
                                ExternalSourceKind::Navidrome => "Navidrome",
                            };
                            let detail = server_name(&source.server_url)
                                .filter(|host| host != &source.name)
                                .map_or_else(|| kind.to_owned(), |host| format!("{kind} · {host}"));
                            let name = source.name.clone();
                            let restore = focus_source.as_ref() == Some(&source.id);
                            let choice = SourceChoice { owner, source };
                            let delete = choice.clone();
                            let remove = i18n.t("external-source-remove-connection");
                            let more = list.world_mut().resource::<ResSvgIcons>().icons.more();
                            let (button, hovered, tab, mut classes, accessible) = ds::icon_button_root(name.clone(), ButtonKind::Ghost);
                            classes.remove("icon-button");
                            classes.add("ly-choice");
                            let row = list.spawn((
                                Node::default(), ClassList::new("ordinary-source-saved-row"),
                                children![
                                    (button, hovered, tab, classes, accessible, Node::default(), ds::ChoiceItem, choice, observe(select_source),
                                        children![ds::choice_icon(icon.clone()), ds::choice_copy(name, detail)]),
                                    ds::compact_action_menu(i18n.t("player-more"), more, bsn_list! {
                                        @ds::menu_item(bsn_list! { @ds::label(remove, false) ClassList::new("button-label") })
                                            ClassList::new("menu-item button-danger")
                                            on(move |event: On<Activate>, mut commands: Commands| {
                                                delete_source(event.entity, delete.clone(), &mut commands);
                                            })
                                    })
                                ],
                            )).id();
                            if restore {
                                let world = list.world_mut();
                                let button = world.get::<Children>(row).expect("source row")[0];
                                if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
                                    focus.set(button, bevy::input_focus::FocusCause::Auto);
                                }
                            }
                        }
                    });
                        body.spawn((
                            FormMessage(owner),
                            Text::default(),
                            Node {
                                display: Display::None,
                                ..default()
                            },
                            ClassList::new("ordinary-external-form-error"),
                        ));
                    });
                }
                Err(error) => {
                    let text = connection_error(&i18n, ExternalSourceKind::WebDav, &error);
                    container.with_children(|list| {
                        list.spawn((
                            FormMessage(owner),
                            Text::new(text),
                            ClassList::new("ordinary-external-form-error"),
                        ));
                        list.spawn((
                            ds::labelled_button(i18n.t("catalog-detail-retry"), ButtonKind::Ghost, None),
                            observe(move |_: On<TapActivate>, mut commands: Commands| {
                                request_sources(&mut commands, owner)
                            }),
                        ));
                    });
                }
            }
        });
        Ok(cq)
    }));
}

fn select_source(event: On<TapActivate>, choices: Query<&SourceChoice>, mut commands: Commands) {
    let Ok(choice) = choices.get(event.entity) else { return };
    let choice = choice.clone();
    commands.queue(move |world: &mut World| {
        let Some(list) = world.get::<SourceList>(choice.owner) else {
            return;
        };
        let opener = list.opener;
        dismiss_owned(world, choice.owner);
        world.trigger(OpenExternalScope {
            source: choice.source,
            opener,
        });
    });
}

fn delete_source(button: Entity, choice: SourceChoice, commands: &mut Commands) {
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .remove_external_source(RemoveExternalSourceInvoke {
                source_id: choice.source.id,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get::<SourceList>(choice.owner).is_none() {
                return;
            }
            if let Ok(mut button) = world.get_entity_mut(button) {
                button.remove::<InteractionDisabled>();
            }
            match result {
                Ok(()) => request_sources(&mut world.commands(), choice.owner),
                Err(error) => {
                    let text = connection_error(world.resource::<I18n>(), choice.source.kind, &error);
                    message(world, choice.owner, &text);
                }
            }
        });
        Ok(cq)
    }));
}

fn open_scope(
    event: On<OpenExternalScope>,
    mut commands: Commands,
    popups: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
) {
    let OpenExternalScope { source, opener } = event.event().clone();
    if source.kind == ExternalSourceKind::WebDav {
        commands.trigger(OpenPathBrowser {
            purpose: PathBrowserPurpose::ExternalLibrary {
                source_id: source.id,
                source_name: source.name,
                opener,
            },
            mode: BrowserSelectionMode::Directory,
            filter: None,
        });
        return;
    }
    let Ok(popup) = popups.single() else { return };
    let i18n = i18n.clone();
    let server = icons.icons.server();
    commands.queue(move |world: &mut World| {
        let Some((root, _, shell)) = mount_source_dialog(
            world,
            popup,
            "external-source-scope",
            opener,
            (i18n.t("external-source-select-library"), None),
            None,
        ) else {
            return;
        };
        world.entity_mut(root).insert((
            ReturnToSourceChooser(opener, SourceFocus::Saved(source.id.clone())),
            observe(on_scope_hidden),
        ));
        world.spawn((
            ChildOf(shell.body),
            Node::default(),
            ClassList::new("ordinary-source-server"),
            children![
                ds::button_icon(server),
                (
                    Text::new(source.name.clone()),
                    ClassList::new("ordinary-source-description")
                ),
            ],
        ));
        crate::ui::popup::dialog_slot(world, shell.body, "ordinary-source-scope").insert((
            Name::new("external_scope_options"),
            ScopeForm {
                modal: root,
                source,
                selected: None,
                busy: false,
            },
        ));
        world.entity_mut(shell.body).with_children(|body| {
            body.spawn((
                ScopeList(shell.body),
                Node::default(),
                ClassList::new("ordinary-source-options"),
                bevy::ui_widgets::RadioGroup,
                observe(bevy::ui_widgets::radio_self_update),
            ));
            body.spawn((
                FormMessage(shell.body),
                Text::default(),
                Node {
                    display: Display::None,
                    ..default()
                },
                ClassList::new("ordinary-external-form-error"),
            ));
        });
        world.entity_mut(shell.footer).with_children(|footer| {
            footer.spawn((
                ds::labelled_button(i18n.t("cancel"), ButtonKind::Ghost, None),
                observe(|event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(RequestClose { source: event.entity });
                }),
            ));
            footer.spawn((
                Name::new("external_scope_submit"),
                ds::labelled_button(i18n.t("external-source-add-selected"), ButtonKind::Primary, None),
                ScopeSubmit(shell.body),
                InteractionDisabled,
                observe(submit_scope),
            ));
        });
    });
}

pub(super) fn on_scope_hidden(
    event: On<Insert<Visibility>>,
    scopes: Query<(&Visibility, &ReturnToSourceChooser)>,
    mut commands: Commands,
) {
    let Ok((&Visibility::Hidden, back)) = scopes.get(event.entity) else {
        return;
    };
    let opener = back.0;
    let source = back.1.clone();
    commands.queue(move |world: &mut World| resume(world, opener, source));
}

fn load_scopes(event: On<Add<ScopeList>>, mut commands: Commands, lists: Query<&ScopeList>, forms: Query<&ScopeForm>) {
    let Ok(list) = lists.get(event.entity) else { return };
    let Ok(form) = forms.get(list.0) else { return };
    request_scopes(&mut commands, list.0, event.entity, form.source.id.clone());
}

fn request_scopes(commands: &mut Commands, owner: Entity, list: Entity, source_id: String) {
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .browse_external_source(BrowseExternalSourceInvoke {
                source_id: source_id.clone(),
                path: None,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get::<ScopeForm>(owner).is_none() || world.get::<ScopeList>(list).is_none() {
                return;
            }
            let i18n = world.resource::<I18n>().clone();
            match result {
                Ok(result) => {
                    world.entity_mut(list).despawn_children();
                    message(world, owner, "");
                    world.entity_mut(list).with_children(|rows| {
                        let all = ExternalSourceScope {
                            id: String::new(),
                            name: i18n.t("external-source-all"),
                        };
                        for scope in std::iter::once(all).chain(result.entries) {
                            let bound = result.bound_scope_ids.contains(&scope.id);
                            let hint = if scope.id.is_empty() {
                                i18n.t("external-source-all-hint")
                            } else {
                                String::new()
                            };
                            let copy = ds::choice_copy(scope.name.clone(), hint);
                            let mut row = rows.spawn(ui_widget::radio(
                                (ScopeChoice { owner, value: scope }, observe(select_scope)),
                                Spawn(copy),
                            ));
                            if bound {
                                row.insert(InteractionDisabled).with_child((
                                    Text::new(i18n.t("external-source-bound")),
                                    ClassList::new("ly-choice-detail"),
                                    Pickable::IGNORE,
                                ));
                            }
                        }
                    });
                }
                Err(error) => {
                    let text = connection_error(&i18n, ExternalSourceKind::Navidrome, &error);
                    message(world, owner, &text);
                    world.entity_mut(list).despawn_children();
                    world.entity_mut(list).with_child((
                        ds::labelled_button(i18n.t("catalog-detail-retry"), ButtonKind::Ghost, None),
                        observe(move |_: On<TapActivate>, mut commands: Commands| {
                            request_scopes(&mut commands, owner, list, source_id.clone())
                        }),
                    ));
                }
            }
        });
        Ok(cq)
    }));
}

fn select_scope(
    event: On<bevy::ui_widgets::ValueChange<bool>>,
    choices: Query<&ScopeChoice, Without<InteractionDisabled>>,
    mut forms: Query<&mut ScopeForm>,
    submits: Query<(Entity, &ScopeSubmit)>,
    mut commands: Commands,
) {
    if !event.value {
        return;
    }
    let Ok(choice) = choices.get(event.event_target()) else {
        return;
    };
    let Ok(mut form) = forms.get_mut(choice.owner) else {
        return;
    };
    if form.busy {
        return;
    }
    form.selected = Some(choice.value.clone());
    for (entity, submit) in &submits {
        if submit.0 == choice.owner {
            commands.entity(entity).remove::<InteractionDisabled>();
        }
    }
}

fn submit_scope(
    event: On<TapActivate>,
    submits: Query<&ScopeSubmit>,
    mut forms: Query<&mut ScopeForm>,
    mut commands: Commands,
) {
    let Ok(submit) = submits.get(event.entity) else { return };
    let Ok(mut form) = forms.get_mut(submit.0) else { return };
    if form.busy {
        return;
    }
    let Some(scope) = form.selected.clone() else { return };
    form.busy = true;
    let name = if scope.id.is_empty() {
        form.source.name.clone()
    } else {
        scope.name
    };
    add_library(
        &mut commands,
        AddExternalLibraryInvoke {
            name,
            source_id: form.source.id.clone(),
            scope: ExternalLibraryScope::Navidrome {
                music_folder_id: (!scope.id.is_empty()).then_some(scope.id),
            },
            auto_update: true,
        },
        Some(submit.0),
    );
}

fn external_folder_selected(
    event: On<BrowserSelected>,
    mut commands: Commands,
    overlays: Query<Entity, With<crate::ui::widget::folder_browser::FolderBrowserOverlay>>,
) {
    let BrowserSelected::Directory {
        purpose: PathBrowserPurpose::ExternalLibrary { source_id, .. },
        path,
    } = event.event()
    else {
        return;
    };
    let Ok(owner) = overlays.single() else { return };
    let name = String::new();
    add_library(
        &mut commands,
        AddExternalLibraryInvoke {
            name,
            source_id: source_id.clone(),
            scope: ExternalLibraryScope::WebDav { path: path.clone() },
            auto_update: true,
        },
        Some(owner),
    );
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Tasks, app};
    use super::*;
    use lianyin_share::structs::invoke::Ivk;

    // T2: actual selection and retry, with typed Invoke as the UI boundary.
    // HTTP scope and background work are covered by the Handler journey.
    #[tokio::test]
    async fn external_source_navidrome_requires_selection_and_retries_selected_scope() {
        let mut app = app();
        app.world_mut().trigger(OpenExternalScope {
            source: ExternalSourceSummary {
                id: "server".into(),
                name: "Server".into(),
                kind: ExternalSourceKind::Navidrome,
                server_url: "https://example.invalid/".into(),
            },
            opener: Entity::PLACEHOLDER,
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::BrowseExternalSource(reply, request)) = rx.recv().await else {
                panic!("list actual music folders")
            };
            assert_eq!(request.source_id, "server");
            reply
                .send(Ok(BrowseExternalSourceReturn {
                    bound_scope_ids: [String::new()].into(),
                    current_path: String::new(),
                    parent_path: None,
                    entries: vec![ExternalSourceScope {
                        id: "one".into(),
                        name: "Music".into(),
                    }],
                }))
                .unwrap();
        });
        let mut cq = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap();
        responder.await.unwrap();
        cq.apply(app.world_mut());
        app.world_mut().flush();
        let submit = app
            .world_mut()
            .query::<(Entity, &ScopeSubmit)>()
            .iter(app.world())
            .next()
            .unwrap()
            .0;
        assert!(app.world().get::<InteractionDisabled>(submit).is_some());
        app.world_mut().trigger(TapActivate { entity: submit });
        app.world_mut().flush();
        assert!(app.world().resource::<Tasks>().0.is_empty());
        let all = app
            .world_mut()
            .query::<(Entity, &ScopeChoice)>()
            .iter(app.world())
            .find(|(_, choice)| choice.value.id.is_empty())
            .unwrap()
            .0;
        assert!(app.world().get::<InteractionDisabled>(all).is_some());
        app.world_mut()
            .entity_mut(all)
            .trigger(|source| bevy::ui_widgets::ValueChange {
                source,
                value: true,
                is_final: true,
            });
        app.world_mut().flush();
        assert!(app.world().get::<InteractionDisabled>(submit).is_some());
        let choice = app
            .world_mut()
            .query::<(Entity, &ScopeChoice)>()
            .iter(app.world())
            .find(|(_, choice)| choice.value.id == "one")
            .unwrap()
            .0;
        app.world_mut()
            .entity_mut(choice)
            .trigger(|source| bevy::ui_widgets::ValueChange {
                source,
                value: true,
                is_final: true,
            });
        app.world_mut().flush();
        assert!(app.world().get::<InteractionDisabled>(submit).is_none());
        for success in [false, true] {
            app.world_mut().trigger(TapActivate { entity: submit });
            app.world_mut().flush();
            let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let responder = tokio::spawn(async move {
                let Some(Ivk::AddExternalLibrary(reply, request)) = rx.recv().await else {
                    panic!("add explicitly selected scope")
                };
                assert_eq!(request.source_id, "server");
                assert_eq!(
                    request.scope,
                    ExternalLibraryScope::Navidrome {
                        music_folder_id: Some("one".into())
                    }
                );
                if !success {
                    reply.send(Err(ExternalSourceError::Timeout.into())).unwrap();
                    return;
                }
                reply
                    .send(Ok(AddExternalLibraryReturn {
                        library_id: "library".into(),
                        update: None,
                        update_start_failed: false,
                    }))
                    .unwrap();
                let Some(Ivk::GetLibrary(reply, _)) = rx.recv().await else {
                    panic!("refresh library consumer")
                };
                reply.send(Ok(vec![])).unwrap();
            });
            let mut cq = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
                .await
                .unwrap();
            responder.await.unwrap();
            cq.apply(app.world_mut());
            app.world_mut().flush();
            if !success {
                let form = app.world_mut().query::<&ScopeForm>().iter(app.world()).next().unwrap();
                assert!(!form.busy);
                assert_eq!(form.selected.as_ref().unwrap().id, "one");
                assert!(
                    app.world_mut()
                        .query::<(&FormMessage, &Text)>()
                        .iter(app.world())
                        .any(|(_, text)| text.0.contains("timed out"))
                );
            }
        }
        app.update();
        app.update();
        assert_eq!(app.world_mut().query::<&ScopeForm>().iter(app.world()).count(), 0);
    }
}
