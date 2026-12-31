//! Reusable connection forms. Scope selection and library creation are separate.
use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::popup::PopupLayer,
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
use lianyin_share::structs::{
    external_source::*,
    invoke::{CatalogInitialUpdate, GetLibraryInvoke, InvokeSenderTrait, ParentFilter},
};
use ui_widget::{
    TapActivate, TextInputValue,
    design_system::{self as ds, ButtonKind},
};

mod cue;
mod sources;
pub(super) use sources::{SourceChooserOpener, SourceFocus, resume};

#[derive(Event, Clone)]
pub(crate) struct ChooseLibrarySource {
    pub owner: Entity,
}
#[derive(Event, Clone)]
pub(crate) struct OpenExternalLibrary {
    pub opener: Entity,
    pub kind: ExternalSourceKind,
    pub auth_root: Option<String>,
}
#[derive(Component)]
struct ConnectionForm {
    overlay: Entity,
    submit: Entity,
    fields: [Entity; 4],
    kind: ExternalSourceKind,
    auth_root: Option<String>,
    busy: bool,
    generation: u64,
    suggested_name: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Url,
    Username,
    Password,
}
#[derive(Component)]
struct FormField(Field);
#[derive(Component)]
struct Submit {
    owner: Entity,
}
#[derive(Component)]
struct FormMessage(Entity);

#[derive(Component)]
pub(super) struct LibraryAuthenticationBackdrop {
    pub overlay: Entity,
    pub opener: Entity,
}

fn clear_form_focus(event: On<Remove<FormField>>, focus: Option<ResMut<bevy::input_focus::InputFocus>>) {
    if let Some(mut focus) = focus {
        if focus.get() == Some(event.entity) {
            focus.clear();
        }
    }
}

pub(crate) struct ExternalLibraryDialogPlugin;
impl Plugin for ExternalLibraryDialogPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(sources::choose)
            .add_observer(open)
            .add_observer(clear_form_focus)
            .add_systems(Update, sync_submit_availability);
        sources::install(app);
    }
}

fn open(
    event: On<OpenExternalLibrary>,
    mut commands: Commands,
    popups: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
) {
    let Ok(popup) = popups.single() else { return };
    let request = event.event().clone();
    let i18n = i18n.clone();
    let close_icon = icons.icons.x();
    commands.queue(move |world: &mut World| {
        let auth = request.auth_root.is_some();
        let webdav = request.kind == ExternalSourceKind::WebDav;
        let title = i18n.t(if auth {
            "external-source-auth"
        } else if webdav {
            "external-source-new-webdav"
        } else {
            "external-source-new-navidrome"
        });
        let Some((root, panel, shell)) = mount_source_dialog(
            world,
            popup,
            "external-source-form",
            request.opener,
            (title, None),
            auth.then(|| (i18n.t("close"), close_icon)),
        ) else {
            return;
        };
        if !auth {
            world.entity_mut(root).insert((
                sources::ReturnToSourceChooser(request.opener, SourceFocus::Server(request.kind)),
                observe(sources::on_scope_hidden),
            ));
        }
        if auth {
            world.entity_mut(panel).insert(ClassList::new(
                "dialog ly-standard-dialog ordinary-external-form password-form",
            ));
        }
        crate::ui::popup::dialog_slot(world, shell.body, "ordinary-external-form-body")
            .insert(Name::new("external_source_body"));
        world
            .entity_mut(shell.footer)
            .insert(Name::new("external_source_footer"));

        let owner = world
            .spawn((
                ChildOf(shell.body),
                Name::new("external_source_fields"),
                Node::default(),
                ClassList::new("ordinary-external-fields"),
            ))
            .id();
        let mut fields = [Entity::PLACEHOLDER; 4];
        world.entity_mut(owner).with_children(|form| {
            for (field, key) in [
                (Field::Url, "external-source-url"),
                (Field::Name, "external-source-name"),
                (Field::Username, "external-source-username"),
                (Field::Password, "external-source-password"),
            ] {
                if auth && field != Field::Password {
                    continue;
                }
                let props = match field {
                    Field::Name => ui_widget::TextInputProps {
                        placeholder: i18n.t("external-source-name-hint"),
                        ..super::user_text_input::required_name()
                    },
                    Field::Url => ui_widget::TextInputProps {
                        placeholder: "https://music.example.com".into(),
                        ..super::user_text_input::external_source_url()
                    },
                    Field::Username | Field::Password => ui_widget::TextInputProps {
                        placeholder: if auth {
                            String::new()
                        } else {
                            i18n.t("external-source-optional")
                        },
                        masked: field == Field::Password,
                        ..default()
                    },
                };
                let label = i18n.t(key);
                let mut accessible = accesskit::Node::new(if field == Field::Password {
                    accesskit::Role::PasswordInput
                } else {
                    accesskit::Role::TextInput
                });
                accessible.set_label(label.clone());
                let node = form
                    .spawn(ui_widget::dialog_field(
                        &label,
                        (
                            FormField(field),
                            AccessibilityNode(accessible),
                            ui_widget::dialog_input(props),
                        ),
                    ))
                    .id();
                let world = form.world_mut();
                let input = world
                    .get::<Children>(node)
                    .and_then(|children| {
                        children
                            .iter()
                            .find(|child| world.get::<FormField>(*child).is_some_and(|marker| marker.0 == field))
                    })
                    .expect("field supplies an editor");
                if field == Field::Url || auth {
                    world.entity_mut(input).insert(AutoFocus);
                }
                fields[field as usize] = input;
            }
            form.spawn((
                Name::new("external_source_error"),
                FormMessage(owner),
                Text::default(),
                Node {
                    display: Display::None,
                    ..default()
                },
                ClassList::new("ordinary-external-form-error"),
            ));
        });

        // The password-only reference puts Save in the scrolling form.
        let actions = if auth {
            world.entity_mut(shell.footer).insert(Node {
                display: Display::None,
                ..default()
            });
            owner
        } else {
            shell.footer
        };
        let buttons = world
            .spawn((
                ChildOf(actions),
                Node::default(),
                ClassList::new("ordinary-external-form-actions"),
            ))
            .id();
        if !auth {
            world.spawn((
                ChildOf(buttons),
                ds::labelled_button(i18n.t("library-detail-back"), ButtonKind::Ghost, None),
                observe(|event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(RequestClose { source: event.entity });
                }),
            ));
        }
        let label = i18n.t(submit_label(auth, webdav));
        let submit = world
            .spawn((
                ChildOf(buttons),
                Name::new("external_source_submit"),
                ds::labelled_button(label, ButtonKind::Primary, None),
                Submit { owner },
                observe(submit),
            ))
            .id();
        if !auth {
            world.entity_mut(submit).insert(InteractionDisabled);
        }
        world.entity_mut(owner).insert(ConnectionForm {
            overlay: root,
            submit,
            fields,
            kind: request.kind,
            auth_root: request.auth_root,
            busy: false,
            generation: 0,
            suggested_name: (!auth).then(String::new),
        });
        if auth {
            let parent = std::iter::successors(Some(request.opener), |entity| {
                world.get::<ChildOf>(*entity).map(ChildOf::parent)
            })
            .find(|entity| world.get::<ds::DismissibleModal>(*entity).is_some());
            if let Some(parent) = parent {
                world.entity_mut(parent).insert(LibraryAuthenticationBackdrop {
                    overlay: root,
                    opener: request.opener,
                });
            }
        }
    });
}

pub(crate) fn mount_source_dialog(
    world: &mut World,
    popup: Entity,
    id: &'static str,
    opener: Entity,
    heading: (String, Option<String>),
    close: Option<(String, bevy_resvg::prelude::UiSvg)>,
) -> Option<(Entity, Entity, ds::DialogShell)> {
    if !world.entities().contains(popup) {
        return None;
    }
    let (title, description) = heading;
    let heading = title.clone();
    let close = close.map(|(label, icon)| bsn! { @ds::modal_close_button(label, icon) });
    let description = description.map(|text| bsn! { Text(text) ClassList::new("ordinary-source-description") });
    let ds::MountedDialog {
        root,
        panel,
        slots: shell,
    } = crate::ui::popup::mount_standard_dialog(
        world,
        popup,
        opener,
        id,
        title,
        "ordinary-external-form",
        bsn_list! {
            Node::default() ClassList::new("ordinary-source-heading") Children [
                Text(heading) ClassList::new("ly-dialog-title")
                --
                {description}
            ]
            --
            {close}
        },
    )?;
    Some((root, panel, shell))
}

fn submit_label(auth: bool, webdav: bool) -> &'static str {
    if auth {
        "external-source-save"
    } else if webdav {
        "external-source-connect-folder"
    } else {
        "external-source-connect-library"
    }
}

fn server_name(address: &str) -> Option<String> {
    let address = address.trim();
    address.split_once("://")?;
    let url = url::Url::parse(address).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.host_str().map(str::to_owned)
}

fn ready_to_connect(name: &str, url: &str) -> bool {
    !url.trim().is_empty() && (!name.trim().is_empty() || server_name(url).is_none())
}

fn sync_submit_availability(
    mut forms: Query<&mut ConnectionForm>,
    mut values: Query<&mut TextInputValue>,
    buttons: Query<(Has<InteractionDisabled>, &Children), With<Submit>>,
    mut labels: Query<&mut Text>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    for mut form in &mut forms {
        let disabled = if form.auth_root.is_some() {
            if !form.is_changed() {
                continue;
            }
            form.busy
        } else {
            let Ok([mut name, url]) =
                values.get_many_mut([form.fields[Field::Name as usize], form.fields[Field::Url as usize]])
            else {
                continue;
            };
            if !form.is_changed() && !name.is_changed() && !url.is_changed() {
                continue;
            }
            if let Some(previous) = &form.suggested_name {
                if name.0 != *previous {
                    form.suggested_name = None;
                } else if url.is_changed() {
                    let suggestion = server_name(&url.0).unwrap_or_default();
                    if name.0 != suggestion {
                        name.0.clone_from(&suggestion);
                        form.suggested_name = Some(suggestion);
                    }
                }
            }
            form.busy || !ready_to_connect(&name.0, &url.0)
        };
        if let Ok((current, children)) = buttons.get(form.submit) {
            if form.is_changed()
                && form.auth_root.is_none()
                && let Some(mut label) = children
                    .iter()
                    .find(|child| labels.contains(*child))
                    .and_then(|child| labels.get_mut(child).ok())
            {
                label.0 = i18n.t(if form.busy {
                    "external-source-connecting"
                } else {
                    submit_label(false, form.kind == ExternalSourceKind::WebDav)
                });
            }
            if disabled == current {
                continue;
            }

            if disabled {
                commands.entity(form.submit).try_insert(InteractionDisabled);
            } else {
                commands.entity(form.submit).try_remove::<InteractionDisabled>();
            }
        }
    }
}

/// Called from an already deferred command/result. Do not close a newer dialog.
fn dismiss_owned(world: &mut World, owner: Entity) {
    let mut node = owner;
    loop {
        if world.get::<ds::DismissibleModal>(node).is_some() {
            if world.resource::<ds::OpenOverlays>().top() == Some(node) {
                world.trigger(RequestClose { source: node });
            } else {
                world.despawn(node);
            }
            return;
        }
        let Some(parent) = world.get::<ChildOf>(node) else {
            return;
        };
        node = parent.parent();
    }
}

fn submit(
    event: On<TapActivate>,
    submits: Query<&Submit>,
    fields: Query<&TextInputValue>,
    mut forms: Query<&mut ConnectionForm>,
    mut commands: Commands,
) {
    let Ok(submit) = submits.get(event.entity) else { return };
    let owner = submit.owner;
    let Ok(mut form) = forms.get_mut(owner) else { return };
    if form.busy {
        return;
    }
    let value = |field: Field| {
        fields
            .get(form.fields[field as usize])
            .map(|value| value.0.clone())
            .unwrap_or_default()
    };
    let name = value(Field::Name);
    let url = value(Field::Url);
    if form.auth_root.is_none() && !ready_to_connect(&name, &url) {
        return;
    }
    if form.auth_root.is_none() && server_name(&url).is_none() {
        let field = form.fields[Field::Url as usize];
        commands.queue(move |world: &mut World| {
            let error = world.resource::<I18n>().t("external-source-invalid-address");
            message(world, owner, &error);
            if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
                focus.set(field, bevy::input_focus::FocusCause::Auto);
            }
        });
        return;
    }
    let connection = ExternalSourceConnection {
        kind: form.kind,
        server_url: url,
        username: value(Field::Username),
        password: value(Field::Password),
        music_folder_id: None,
    };
    let root = form.auth_root.clone();
    let submitted = (
        connection.server_url.clone(),
        connection.username.clone(),
        connection.password.clone(),
    );
    form.busy = true;
    form.generation += 1;
    let generation = form.generation;
    let overlay = form.overlay;
    let inputs = form.fields;
    let button = form.submit;
    commands.queue(move |world: &mut World| message(world, owner, ""));
    commands.entity(owner).insert(InteractionDisabled);
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = if let Some(root) = root {
            ivk.update_external_library_auth(UpdateExternalLibraryAuthInvoke {
                library_id: root,
                password: connection.password,
            })
            .await
            .map(|()| None)
        } else {
            ivk.save_external_source(SaveExternalSourceInvoke { name, connection })
                .await
                .map(Some)
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get::<Visibility>(overlay) == Some(&Visibility::Hidden) {
                return;
            }
            let Some(mut form) = world.get_mut::<ConnectionForm>(owner) else {
                return;
            };
            if form.generation != generation {
                return;
            }
            form.busy = false;
            let kind = form.kind;
            world.entity_mut(owner).remove::<InteractionDisabled>();
            world.entity_mut(button).remove::<InteractionDisabled>();
            let value = |world: &World, field: Field| {
                world
                    .get::<TextInputValue>(inputs[field as usize])
                    .map(|v| v.0.as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
            if (
                value(world, Field::Url),
                value(world, Field::Username),
                value(world, Field::Password),
            ) != submitted
            {
                return;
            }
            match result {
                Ok(Some(source)) => {
                    let opener = world
                        .get::<ds::DismissibleModal>(overlay)
                        .expect("connection modal")
                        .return_focus;
                    world.entity_mut(overlay).remove::<sources::ReturnToSourceChooser>();
                    dismiss_owned(world, overlay);
                    world.trigger(sources::OpenExternalScope { source, opener });
                }
                Ok(None) => {
                    dismiss_owned(world, overlay);
                    let text = world.resource::<I18n>().t("external-source-saved");
                    world.trigger(ui_widget::ShowToast::success(text));
                }
                Err(error) => {
                    let text = connection_error(world.resource::<I18n>(), kind, &error);
                    message(world, owner, &text);
                }
            }
        });
        Ok(cq)
    }));
}

pub(crate) fn connection_error(i18n: &I18n, kind: ExternalSourceKind, error: &anyhow::Error) -> String {
    let key = match error.downcast_ref::<ExternalSourceError>() {
        Some(ExternalSourceError::Authentication) => "external-source-error-authentication",
        Some(ExternalSourceError::Forbidden) => "external-source-error-forbidden",
        Some(ExternalSourceError::Missing) => "external-source-error-missing",
        Some(ExternalSourceError::InvalidAddress) => "external-source-error-address",
        Some(ExternalSourceError::InUse) => "external-source-error-in-use",
        Some(ExternalSourceError::Timeout) => "external-source-error-timeout",
        Some(ExternalSourceError::Connection) => "external-source-error-connection",
        Some(ExternalSourceError::Transport) => "external-source-error-network",
        Some(ExternalSourceError::Protocol) => match kind {
            ExternalSourceKind::WebDav => "external-source-error-webdav",
            ExternalSourceKind::Navidrome => "external-source-error-navidrome",
        },
        Some(ExternalSourceError::HttpStatus(status)) => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("status", i64::from(*status));
            return i18n.t_args(
                if (300..400).contains(status) {
                    "external-source-error-redirect"
                } else {
                    "external-source-error-http"
                },
                &args,
            );
        }
        _ => "external-source-failed",
    };
    i18n.t(key)
}

fn present_added(world: &mut World, result: AddExternalLibraryReturn) {
    if let Some(view) = result.update {
        super::catalog_update_dialog::present_initial_update(world, CatalogInitialUpdate::Started(view));
    } else if result.update_start_failed {
        super::catalog_update_dialog::present_initial_update(world, CatalogInitialUpdate::StartFailed);
    }
}

fn message(world: &mut World, owner: Entity, value: &str) {
    for (marker, mut text, mut node) in world.query::<(&FormMessage, &mut Text, &mut Node)>().iter_mut(world) {
        if marker.0 == owner {
            text.0 = value.to_owned();
            node.display = if value.is_empty() { Display::None } else { Display::Flex };
        }
    }
}

fn add_library(commands: &mut Commands, params: AddExternalLibraryInvoke, owner: Option<Entity>) {
    let kind = match params.scope {
        ExternalLibraryScope::WebDav { .. } => ExternalSourceKind::WebDav,
        _ => ExternalSourceKind::Navidrome,
    };
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.add_external_library(params).await;
        let libraries = if result.is_ok() {
            ivk.get_library(GetLibraryInvoke {
                ids: None,
                parent_filter: ParentFilter::Root,
            })
            .await
            .ok()
        } else {
            None
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Some(owner) = owner {
                if let Some(mut form) = world.get_mut::<sources::ScopeForm>(owner) {
                    form.busy = false;
                }
            }
            match result {
                Ok(added) => {
                    if let Some(libs) = libraries {
                        crate::ui::view::library::libs_command(CommandQueue::default(), libs).apply(world);
                    }
                    if let Some(owner) = owner {
                        if let Some(form) = world.get::<sources::ScopeForm>(owner) {
                            let modal = form.modal;
                            if let Some(dialog) = world.get::<ds::DismissibleModal>(modal) {
                                crate::ui::view::library::show_added_library(world, dialog.return_focus);
                            }
                            world.entity_mut(modal).remove::<sources::ReturnToSourceChooser>();
                        }
                        if kind == ExternalSourceKind::WebDav {
                            super::folder_browser::finish_external_add(world, owner, true);
                        } else {
                            dismiss_owned(world, owner);
                        }
                    }
                    crate::ui::view::home::refresh_home_library_sections(world);
                    present_added(world, added);
                }
                Err(error) => {
                    let text = connection_error(world.resource::<I18n>(), kind, &error);
                    if let Some(owner) = owner
                        && kind == ExternalSourceKind::WebDav
                    {
                        super::folder_browser::finish_external_add(world, owner, false);
                        world.trigger(ui_widget::ShowToast::danger(text));
                    } else if let Some(owner) = owner {
                        message(world, owner, &text);
                    } else {
                        world.trigger(ui_widget::ShowToast::danger(text));
                    }
                }
            }
        });
        Ok(cq)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::invoke::Ivk;
    #[derive(Resource, Default)]
    pub(super) struct Tasks(pub(super) Vec<AsyncTask>);
    pub(super) fn app() -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            ExternalLibraryDialogPlugin,
            ui_widget::DialogPlugin,
            ds::OverlayPlugin,
            super::super::catalog_update_dialog::CatalogUpdateDialogPlugin,
            super::super::folder_browser::FolderBrowserPlugin,
        ))
        .init_asset::<bevy_resvg::prelude::SvgAsset>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<Tasks>()
        .init_resource::<crate::plugin::ui_redraw_burst::UiRedrawBurst>()
        .init_resource::<bevy::input_focus::InputFocus>()
        .add_message::<bevy::window::RequestRedraw>()
        .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(event.0.take())));
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        app.world_mut().spawn(PopupLayer);
        app
    }

    // T2: one async publication outlives the chooser and replaces only its own progress.
    #[tokio::test]
    async fn cue_progress_becomes_an_actionable_result_even_when_scan_is_busy() {
        use super::super::folder_browser::{BrowserSelected, PathBrowserPurpose};
        use lianyin_share::structs::invoke::{ImportCueReturn, LibraryInitialScan};
        use ui_widget::controls::toast::ToastContainer;

        let mut app = app();
        let world = app.world_mut();
        let container = world.spawn(ToastContainer).id();
        let opener = world.spawn_empty().id();
        world.trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportCue { opener },
            path: "/music/disc.cue".into(),
        });
        world.flush();
        let progress = world.get::<Children>(container).unwrap()[0];
        world.despawn(opener);
        let task = world.resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let (result, ()) = tokio::join!(task.0.unwrap()(crate::invoke_sender::InvokeSender { ivk_tx }), async {
            let Some(Ivk::ImportCue(reply, _)) = rx.recv().await else {
                panic!("expected import")
            };
            reply
                .send(Ok(ImportCueReturn::Published {
                    library_id: "main".into(),
                    reused: false,
                    initial_scan: LibraryInitialScan::AlreadyRunning,
                }))
                .unwrap();
        });
        result.unwrap().apply(world);
        world.flush();
        assert!(!world.entities().contains(progress));
        assert!(
            world
                .query::<&Text>()
                .iter(world)
                .any(|t| t.0 == "Tracks saved. The main library is already scanning.")
        );
        let entity = button_with_text(world, "Manage library");
        world.trigger(TapActivate { entity });
        world.flush();
        assert!(world.query::<&Text>().iter(world).any(|t| t.0 == "Main library"));
        app.update();
        let mut read = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let (_, ()) = tokio::join!(
            read.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx }),
            async {
                let Some(Ivk::GetLibrary(reply, request)) = rx.recv().await else {
                    panic!("expected a library lookup, not another import or scan");
                };
                assert_eq!(request.ids, Some(vec!["main".to_owned()]));
                reply.send(Ok(vec![])).unwrap();
            }
        );
    }

    fn field(world: &mut World, field: Field, text: &str) {
        let id = world
            .query::<(Entity, &FormField)>()
            .iter(world)
            .find(|(_, marker)| marker.0 == field)
            .unwrap()
            .0;
        world.get_mut::<ui_widget::TextInputValue>(id).unwrap().0 = text.to_owned();
    }
    fn click(world: &mut World) {
        let entity = world.query::<(Entity, &Submit)>().iter(world).next().unwrap().0;
        world.trigger(TapActivate { entity });
        world.flush();
    }

    fn button_with_text(world: &mut World, label: &str) -> Entity {
        let mut entity = world
            .query::<(Entity, &Text)>()
            .iter(world)
            .find(|(_, text)| text.0 == label)
            .unwrap()
            .0;
        while world.get::<bevy::ui_widgets::Button>(entity).is_none() {
            entity = world.get::<ChildOf>(entity).unwrap().parent();
        }
        entity
    }

    // T2: actual add chooser -> connection -> existing path browser -> scoped
    // creation. Typed Invoke is the UI boundary; real HTTP is covered in backend.
    #[tokio::test]
    async fn external_source_webdav_add_uses_saved_connection_and_directory_picker() {
        let mut app = app();
        app.add_plugins(ui_widget::PooledListPlugin);
        let origin = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(ChooseLibrarySource { owner: origin });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let response = tokio::spawn(async move {
            let Some(Ivk::GetExternalSources(reply)) = rx.recv().await else {
                panic!("source list")
            };
            reply.send(Ok(vec![])).unwrap();
            let Some(Ivk::GetNetworkAudioRetention(reply)) = rx.recv().await else {
                panic!("network retention")
            };
            reply.send(Ok(Default::default())).unwrap();
        });
        let mut cq = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap();
        response.await.unwrap();
        cq.apply(app.world_mut());
        app.world_mut().flush();
        let entity = button_with_text(app.world_mut(), "WebDAV");
        app.world_mut().trigger(TapActivate { entity });
        app.world_mut().flush();
        let button = app
            .world_mut()
            .query_filtered::<Entity, With<Submit>>()
            .single(app.world())
            .unwrap();
        assert!(app.world().get::<InteractionDisabled>(button).is_some());
        click(app.world_mut());
        assert!(app.world().resource::<Tasks>().0.is_empty());
        field(app.world_mut(), Field::Name, "Source");
        field(app.world_mut(), Field::Url, "https://example.invalid/dav/");
        field(app.world_mut(), Field::Username, "user");
        field(app.world_mut(), Field::Password, " password ");
        click(app.world_mut());
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let response = tokio::spawn(async move {
            let Some(Ivk::SaveExternalSource(reply, request)) = rx.recv().await else {
                panic!("save connection without creating library")
            };
            assert_eq!(request.connection.password, " password ");
            reply
                .send(Ok(ExternalSourceSummary {
                    id: "source".into(),
                    name: "Source".into(),
                    kind: ExternalSourceKind::WebDav,
                    server_url: request.connection.server_url,
                }))
                .unwrap();
        });
        let mut cq = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap();
        response.await.unwrap();
        cq.apply(app.world_mut());
        app.world_mut().flush();
        app.update();
        app.update();
        assert_eq!(app.world_mut().query::<&ConnectionForm>().iter(app.world()).count(), 0);
        for (requested, current, parent, entries) in [
            (
                None,
                "/dav/",
                None,
                vec![ExternalSourceScope {
                    id: "/dav/Music/".into(),
                    name: "Music".into(),
                }],
            ),
            (Some("/dav/Music/"), "/dav/Music/", Some("/dav/"), vec![]),
        ] {
            let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let response = tokio::spawn(async move {
                let Some(Ivk::BrowseExternalSource(reply, request)) = rx.recv().await else {
                    panic!("browse source, not local filesystem")
                };
                assert_eq!(request.source_id, "source");
                assert_eq!(request.path.as_deref(), requested);
                reply
                    .send(Ok(BrowseExternalSourceReturn {
                        bound_scope_ids: ["/dav/".to_owned()].into(),
                        current_path: current.into(),
                        parent_path: parent.map(str::to_owned),
                        entries,
                    }))
                    .unwrap();
            });
            let mut cq = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
                .await
                .unwrap();
            response.await.unwrap();
            cq.apply(app.world_mut());
            app.world_mut().flush();
            // The browser delegates row creation to the list's scheduled Build/Bind phases.
            // Supply layout geometry because this harness does not install the renderer.
            let world = app.world_mut();
            let mut lists = world.query_filtered::<&mut ComputedNode, With<ui_widget::PooledList>>();
            for mut computed in lists.iter_mut(world) {
                computed.size = Vec2::new(320., 200.);
                computed.inverse_scale_factor = 1.;
            }
            app.update();
            let label = app.world().resource::<I18n>().t("folder-browser-select-external");
            let confirm = button_with_text(app.world_mut(), &label);
            assert_eq!(
                app.world().get::<InteractionDisabled>(confirm).is_some(),
                current == "/dav/"
            );
            let entity = if requested.is_none() {
                button_with_text(app.world_mut(), "Music")
            } else {
                confirm
            };
            app.world_mut().trigger(TapActivate { entity });
            app.world_mut().flush();
        }
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let response = tokio::spawn(async move {
            let Some(Ivk::AddExternalLibrary(reply, request)) = rx.recv().await else {
                panic!("explicit selected directory")
            };
            assert_eq!(request.source_id, "source");
            assert_eq!(
                request.scope,
                ExternalLibraryScope::WebDav {
                    path: "/dav/Music/".into()
                }
            );
            reply
                .send(Ok(AddExternalLibraryReturn {
                    library_id: "library".into(),
                    update: None,
                    update_start_failed: false,
                }))
                .unwrap();
            let Some(Ivk::GetLibrary(reply, _)) = rx.recv().await else {
                panic!("refresh existing library consumer")
            };
            reply.send(Ok(vec![])).unwrap();
        });
        let mut cq = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap();
        response.await.unwrap();
        cq.apply(app.world_mut());
        app.world_mut().flush();
        // The directory browser owns its deferred destruction. It must already be
        // hidden, and neither of the preceding source modals should still be open.
        let world = app.world_mut();
        assert!(
            world
                .query_filtered::<&Visibility, With<super::super::folder_browser::FolderBrowserOverlay>>()
                .iter(world)
                .all(|visibility| *visibility == Visibility::Hidden)
        );
        assert!(world.query::<&ds::DismissibleModal>().iter(world).next().is_none());
    }
    #[tokio::test]
    async fn external_source_auth_form_preserves_root_and_password_verbatim() {
        let mut app = app();
        let opener = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(OpenExternalLibrary {
            opener,
            kind: ExternalSourceKind::WebDav,
            auth_root: Some("saved-root".into()),
        });
        app.world_mut().flush();
        field(app.world_mut(), Field::Password, " repaired password ");
        let editor = app
            .world_mut()
            .query::<(Entity, &FormField)>()
            .iter(app.world())
            .find(|(_, marker)| marker.0 == Field::Password)
            .unwrap()
            .0;
        app.world_mut()
            .insert_resource(bevy::input_focus::InputFocus::from_entity(editor));
        click(app.world_mut());
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::UpdateExternalLibraryAuth(reply, request)) = rx.recv().await else {
                panic!("real repair invoke");
            };
            assert_eq!(request.library_id, "saved-root");
            assert_eq!(request.password, " repaired password ");
            reply.send(Ok(())).unwrap();
        });
        let mut result = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap();
        responder.await.unwrap();
        result.apply(app.world_mut());
        app.world_mut().flush();
        app.update();
        app.update();
        assert_eq!(
            app.world().resource::<bevy::input_focus::InputFocus>().get(),
            Some(opener)
        );
        assert_eq!(app.world_mut().query::<&FormField>().iter(app.world()).count(), 0);
    }
    // Both connection entry points discard the draft when the dialog closes.
    #[test]
    fn external_source_form_reopens_with_an_empty_password() {
        for auth_root in [None, Some("saved-root".to_owned())] {
            let mut app = app();
            for _ in 0..2 {
                app.world_mut().trigger(OpenExternalLibrary {
                    opener: Entity::PLACEHOLDER,
                    kind: ExternalSourceKind::WebDav,
                    auth_root: auth_root.clone(),
                });
                app.world_mut().flush();
                let password = app
                    .world_mut()
                    .query::<(Entity, &FormField, &ui_widget::TextInputValue)>()
                    .iter(app.world())
                    .find(|(_, marker, _)| marker.0 == Field::Password)
                    .map(|(entity, _, value)| {
                        assert!(value.0.is_empty(), "a new dialog must not refill the password");
                        entity
                    })
                    .unwrap();
                field(app.world_mut(), Field::Password, "synthetic password");
                app.world_mut()
                    .insert_resource(bevy::input_focus::InputFocus::from_entity(password));
                app.world_mut().trigger(RequestClose { source: password });
                app.world_mut().flush();
                app.update();
                app.update();
                assert_eq!(app.world().resource::<bevy::input_focus::InputFocus>().get(), None);
            }
        }
    }
    // T2: actual form activation -> typed Invoke reply -> CQ -> visible message,
    // with failed submissions retaining editable input and restoring interaction.
    #[tokio::test]
    async fn external_source_form_displays_actionable_failures_without_exposing_raw_errors() {
        for (_check, failure, expected) in [
            (
                true,
                anyhow::Error::new(ExternalSourceError::Authentication),
                "Authentication failed",
            ),
            (
                false,
                anyhow::Error::new(ExternalSourceError::Forbidden),
                "Access denied",
            ),
            (true, anyhow::Error::new(ExternalSourceError::Missing), "not found"),
            (true, anyhow::Error::new(ExternalSourceError::Timeout), "timed out"),
            (true, anyhow::Error::new(ExternalSourceError::HttpStatus(405)), "405"),
            (
                true,
                anyhow::Error::new(ExternalSourceError::Protocol),
                "Invalid WebDAV response",
            ),
            (
                true,
                anyhow::anyhow!("private URL and never-display-this-password"),
                "Request failed",
            ),
        ] {
            let mut app = app();
            app.world_mut().trigger(OpenExternalLibrary {
                opener: Entity::PLACEHOLDER,
                kind: ExternalSourceKind::WebDav,
                auth_root: None,
            });
            app.world_mut().flush();
            field(app.world_mut(), Field::Name, "Synthetic library");
            field(app.world_mut(), Field::Url, "https://fixture.invalid/dav/");
            field(app.world_mut(), Field::Password, "never-display-this-password");
            click(app.world_mut());
            let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let responder = tokio::spawn(async move {
                match rx.recv().await.unwrap() {
                    Ivk::SaveExternalSource(reply, _) => {
                        reply.send(Err(failure.context("check handoff"))).unwrap();
                    }
                    _ => panic!("expected connection Invoke"),
                }
            });
            let mut result = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
                .await
                .unwrap();
            responder.await.unwrap();
            result.apply(app.world_mut());
            let text = app
                .world_mut()
                .query::<(&FormMessage, &Text)>()
                .iter(app.world())
                .next()
                .unwrap()
                .1
                .0
                .clone();
            assert!(text.contains(expected), "unexpected visible connection message: {text}");
            assert!(!text.contains("never-display-this-password") && !text.contains("fixture.invalid"));
            assert!(
                app.world_mut()
                    .query::<&ConnectionForm>()
                    .iter(app.world())
                    .all(|form| !form.busy)
            );
            assert_eq!(
                app.world_mut()
                    .query_filtered::<Entity, (With<ConnectionForm>, With<InteractionDisabled>)>()
                    .iter(app.world())
                    .count(),
                0
            );
            assert!(
                app.world_mut()
                    .query::<(&FormField, &ui_widget::TextInputValue)>()
                    .iter(app.world())
                    .any(|(f, v)| f.0 == Field::Password && v.0 == "never-display-this-password")
            );
        }
    }
}
