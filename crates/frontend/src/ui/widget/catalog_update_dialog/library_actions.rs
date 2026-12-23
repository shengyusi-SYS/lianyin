use crate::router_setup::*;
use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{RequestClose, observe},
};
use lianyin_share::structs::invoke::{FavoriteRemoteLibraryInvoke, GetLibraryInvoke, InvokeSenderTrait};
use ui_widget::TapActivate;
use ui_widget::design_system::{self as ds, ButtonKind};

use crate::{
    i18n::I18n,
    plugin::AsyncTask,
    router_setup::{R_LIBRARY_DETAIL, ResLibraryDetailContext},
};

#[derive(Component, Clone)]
pub(crate) struct AcquireCatalogLibrary {
    pub(super) endpoint_id: String,
    pub(super) remote_id: String,
    pub(super) busy: bool,
    pub(super) existing: Option<String>,
}

#[derive(EntityEvent)]
pub(crate) struct SubscribeLibraryRequested {
    pub(super) entity: Entity,
}

/// The page offers one details entry; it does not duplicate the dialog's controls.
pub(crate) fn library_details_button(
    library: lianyin_share::structs::library::Library,
    endpoint_id: Option<String>,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    i18n: I18n,
) -> impl Bundle {
    (
        Name::new("library_detail_actions"),
        ds::icon_button_root(i18n.t("library-detail-info"), ButtonKind::Ghost),
        Node::default(),
        children![(
            icons.info(),
            Node {
                width: Val::Px(20.0),
                height: Val::Px(20.0),
                ..Default::default()
            },
            TextColor::default(),
            bevy::picking::Pickable::IGNORE,
        )],
        observe(move |event: On<TapActivate>, mut commands: Commands| {
            if let Some(endpoint_id) = &endpoint_id {
                super::library_dialog::remote(
                    &mut commands,
                    event.entity,
                    endpoint_id.clone(),
                    library.meta.clone(),
                    library.stats.music_count,
                    library.stats.children_count,
                );
            } else {
                commands.trigger(crate::ui::ui_event::OpenLocalLibraryActionsDialog {
                    opener: event.entity,
                    library_id: library.meta.id.clone(),
                    library_name: library.meta.name.clone(),
                    fallback_music_count: library.stats.music_count,
                    source: library.private.source.clone(),
                });
            }
        }),
    )
}

#[derive(EntityEvent)]
struct OpenRemoteLibraryDetails {
    entity: Entity,
    opener: Entity,
}

/// A card resolves the details target; submitted acquisition outlives its visual owner.
pub(crate) fn remote_library_actions(endpoint_id: String, remote_id: String) -> impl Bundle {
    (
        AcquireCatalogLibrary {
            endpoint_id,
            remote_id,
            busy: false,
            existing: None,
        },
        observe(open_remote_library_details),
    )
}

pub(crate) fn open_remote_library_actions(
    event: On<TapActivate>,
    parents: Query<&ChildOf>,
    owners: Query<(), With<AcquireCatalogLibrary>>,
    mut commands: Commands,
) {
    if let Some(entity) = parents
        .iter_ancestors(event.entity)
        .find(|entity| owners.contains(*entity))
    {
        commands.trigger(OpenRemoteLibraryDetails {
            entity,
            opener: event.entity,
        });
    }
}

fn open_remote_library_details(
    event: On<OpenRemoteLibraryDetails>,
    owners: Query<(
        &AcquireCatalogLibrary,
        &crate::ui::widget::lib_item::UiLibraryItem,
        &crate::ui::widget::lib_item::RemoteLibraryStats,
    )>,
    mut commands: Commands,
) {
    let Ok((control, item, stats)) = owners.get(event.entity) else {
        return;
    };
    if control.busy {
        return;
    }
    super::library_dialog::remote(
        &mut commands,
        event.opener,
        control.endpoint_id.clone(),
        item.meta.clone(),
        stats.0.music_count,
        stats.0.children_count,
    );
}

pub(crate) fn open_folder_library_actions(
    event: On<TapActivate>,
    parents: Query<&ChildOf>,
    cards: Query<&crate::ui::widget::pooled_card_grid::PooledCardData>,
    mut commands: Commands,
) {
    use crate::ui::widget::pooled_card_grid::CardItem;
    let Some(folder) = parents
        .iter_ancestors(event.entity)
        .find_map(|entity| match &cards.get(entity).ok()?.0 {
            CardItem::LibraryFolder(folder) => Some(folder),
            _ => None,
        })
    else {
        return;
    };
    let Some(remote) = &folder.remote_context else {
        return;
    };
    super::library_dialog::remote(
        &mut commands,
        event.entity,
        remote.endpoint_id.clone(),
        lianyin_share::structs::library::LibraryMeta {
            id: folder.library_id.clone(),
            name: folder.name.clone(),
            path: folder.path.clone(),
            cover_hash: folder.cover_hash.clone(),
            ..default()
        },
        folder.music_count as u64,
        folder.children_count as u64,
    );
}

pub(super) fn on_acquire(
    event: On<SubscribeLibraryRequested>,
    mut controls: Query<&mut AcquireCatalogLibrary>,
    mut commands: Commands,
) {
    let Ok(mut control) = controls.get_mut(event.entity) else {
        return;
    };
    if control.busy {
        return;
    }
    if let Some(id) = control.existing.clone() {
        commands.trigger(open_created_library(id));
        commands.trigger(RequestClose { source: event.entity });
        return;
    }
    control.busy = true;
    let request = control.clone();
    let entity = event.entity;
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .favorite_remote_library(FavoriteRemoteLibraryInvoke {
                endpoint_id: request.endpoint_id.clone(),
                library_id: request.remote_id.clone(),
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if control_matches(world, entity, &request) {
                if let Some(mut control) = world.get_mut::<AcquireCatalogLibrary>(entity) {
                    control.busy = false;
                }
                world.entity_mut(entity).remove::<InteractionDisabled>();
            }
            match result {
                Ok(created) => {
                    let update_deferred = matches!(
                        &created.initial_update,
                        lianyin_share::structs::invoke::CatalogInitialUpdate::StartFailed
                    );
                    if !update_deferred {
                        super::present_initial_update(world, created.initial_update);
                    }
                    subscription_toast(world, created.library_id.clone(), update_deferred);
                    if control_matches(world, entity, &request) {
                        super::library_dialog::subscription_saved(world, entity, created.library_id);
                    }
                }
                Err(error) => {
                    tracing::warn!(error = %error, "catalog library could not be acquired");
                    super::warn_ui(world);
                }
            }
        });
        Ok(cq)
    }));
}

fn control_matches(world: &World, entity: Entity, request: &AcquireCatalogLibrary) -> bool {
    world
        .get::<AcquireCatalogLibrary>(entity)
        .is_some_and(|control| control.endpoint_id == request.endpoint_id && control.remote_id == request.remote_id)
}

fn open_created_library(library_id: String) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let library = ivk
            .get_library(GetLibraryInvoke {
                ids: Some(vec![library_id]),
                ..Default::default()
            })
            .await
            .and_then(|libraries| {
                libraries
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("created catalog scope disappeared"))
            });
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| match library {
            Ok(library) => {
                let Some(mut context) = world.get_resource_mut::<ResLibraryDetailContext>() else {
                    return;
                };
                let params = library_detail_args(&library.meta, None);
                context.meta = Some(library.meta);
                context.endpoint_id = None;
                with_page_navigation(world, |router| {
                    if let Err(error) = router.push(page_location(R_LIBRARY_DETAIL, params)) {
                        tracing::warn!(error = ?error, "created catalog library could not be opened");
                    }
                });
            }
            Err(error) => {
                tracing::warn!(error = %error, "catalog library created but navigation read failed");
                super::warn_ui(world);
            }
        });
        Ok(cq)
    })
}

fn subscription_toast(world: &mut World, library_id: String, update_deferred: bool) {
    use ui_widget::controls::toast::{ToastContainer, ToastLevel, toast_item_bundle};
    let Ok(container) = world.query_filtered::<Entity, With<ToastContainer>>().single(world) else {
        return;
    };
    let i18n = world.resource::<I18n>();
    let message = i18n.t(if update_deferred {
        "catalog-update-subscribed-deferred"
    } else {
        "catalog-update-subscribed"
    });
    let label = i18n.t("catalog-update-open-local");
    let notification = world
        .spawn((
            toast_item_bundle(&message, &ToastLevel::Info, 10000),
            crate::ui::layout::OrdinarySkinScope,
            ChildOf(container),
        ))
        .id();
    world.entity_mut(notification).with_children(|parent| {
        parent.spawn((
            ui_widget::design_system::labelled_button(
                (label).into(),
                ui_widget::design_system::ButtonKind::Secondary,
                None,
            ),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.trigger(open_created_library(library_id.clone()));
                commands
                    .entity(notification)
                    .insert((Visibility::Hidden, InteractionDisabled));
                commands.trigger(crate::plugin::DeferredTask::next(move |commands| {
                    commands.entity(notification).try_despawn();
                }));
            }),
        ));
    });
}

#[cfg(test)]
mod tests {
    use super::super::{
        CatalogUpdateUi,
        tests::{Tasks, app, view},
    };
    use super::*;
    use lianyin_share::structs::{
        catalog_metadata::CatalogUpdateTarget,
        sharing::{ContentSource, SharedContentMode},
    };

    fn add_modals(app: &mut App) {
        app.add_plugins((
            bevy::scene::ScenePlugin,
            bevy::input_focus::InputFocusPlugin,
            ui_widget::DialogPlugin,
            ds::OverlayPlugin,
        ));
    }
    use lianyin_share::structs::{
        catalog_metadata::{CatalogUpdateFailedScope, CatalogUpdateFailedScopeKind, CatalogUpdatePhase},
        invoke::{CatalogInitialUpdate, CatalogLibraryCreated, Ivk},
    };

    #[tokio::test]
    async fn external_library_settings_mount_toggle_and_reopen_for_webdav_and_navidrome() {
        // Mount the persisted snapshot through the real switch and exercise its Invoke/CQ handoff.
        use super::super::controls::SubscriptionAutoUpdate;
        use bevy::ui::{Checked, InteractionDisabled};
        use bevy::ui_widgets::ValueChange;
        use lianyin_share::structs::{
            external_source::{ExternalLibrarySummary, ExternalSourceKind},
            library::Library,
        };

        let mut app = app();
        for kind in [ExternalSourceKind::WebDav, ExternalSourceKind::Navidrome] {
            let mut library = Library::empty("external-root".into());
            library.private.external = Some(ExternalLibrarySummary {
                kind,
                auto_update: true,
                source_id: None,
            });
            let i18n = app.world().resource::<I18n>().clone();
            let root = app
                .world_mut()
                .spawn(super::super::controls::library_auto_update_control(&library, &i18n).unwrap())
                .id();
            app.update();
            assert!(
                app.world().resource::<Tasks>().0.is_empty(),
                "the mounted snapshot already has this value"
            );
            let switch = app
                .world_mut()
                .query_filtered::<Entity, With<SubscriptionAutoUpdate>>()
                .single(app.world())
                .expect("external library dialog exposes its automatic update switch");
            assert!(app.world().get::<Checked>(switch).is_some());
            assert!(app.world().get::<InteractionDisabled>(switch).is_none());

            app.world_mut().trigger(ValueChange {
                source: switch,
                value: false,
                is_final: true,
            });
            app.world_mut().flush();
            assert!(app.world().get::<InteractionDisabled>(switch).is_some());
            let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let responder = tokio::spawn(async move {
                let Some(Ivk::SetCatalogSubscriptionAutoUpdate(reply, request)) = rx.recv().await else {
                    panic!("switch must save through the existing subscription owner");
                };
                assert_eq!(request.target, CatalogUpdateTarget::Library("external-root".into()));
                assert!(!request.enabled);
                reply.send(Ok(())).unwrap();
            });
            let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
                .await
                .unwrap();
            responder.await.unwrap();
            queue.apply(app.world_mut());
            assert!(app.world().get::<Checked>(switch).is_none());
            assert!(app.world().get::<InteractionDisabled>(switch).is_none());
            app.world_mut().entity_mut(root).despawn();
            app.world_mut().flush();

            library.private.external.as_mut().unwrap().auto_update = false;
            let i18n = app.world().resource::<I18n>().clone();
            let reopened = app
                .world_mut()
                .spawn(super::super::controls::library_auto_update_control(&library, &i18n).unwrap())
                .id();
            app.update();
            assert!(
                app.world().resource::<Tasks>().0.is_empty(),
                "the mounted snapshot already has this value"
            );
            let (_, checked, disabled) = app
                .world_mut()
                .query_filtered::<(Entity, Has<Checked>, Has<InteractionDisabled>), With<SubscriptionAutoUpdate>>()
                .single(app.world())
                .unwrap();
            assert!(!checked && !disabled, "reopening must use the saved off value");
            app.world_mut().entity_mut(reopened).despawn();
            app.world_mut().flush();
        }
    }

    #[tokio::test]
    async fn acquired_library_navigation_restores_created_scope_after_child_back() {
        // T2: actual successful acquisition-navigation callback, router history,
        // production location codec and detail Invoke; only IO is substituted.
        let mut app = app();
        app.add_plugins(crate::router_setup::TestNavigationPlugin)
            .init_resource::<ResLibraryDetailContext>()
            .insert_resource(crate::ui::viewport::ViewportSize::Medium);
        crate::router_setup::register_page_fixture(
            &mut app,
            R_LIBRARY_DETAIL,
            crate::router_setup::test_support::library_detail_fixture,
        );
        let request = AcquireCatalogLibrary {
            endpoint_id: "peer".into(),
            remote_id: "remote".into(),
            busy: false,
            existing: None,
        };
        app.world_mut().spawn(request);
        let created = lianyin_share::structs::library::Library {
            meta: lianyin_share::structs::library::LibraryMeta {
                id: "created-a".into(),
                name: "Acquired A".into(),
                path: "/a".into(),
                ..default()
            },
            ..default()
        };
        let mut task = open_created_library(created.meta.id.clone());
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
        let respond = async {
            let Ivk::GetLibrary(reply, args) = rx.recv().await.unwrap() else {
                panic!("created library read")
            };
            assert_eq!(args.ids, Some(vec!["created-a".into()]));
            reply.send(Ok(vec![created])).unwrap();
        };
        let (result, ()) = tokio::join!(run, respond);
        result.unwrap().apply(app.world_mut());
        crate::router_setup::test_support::settle_navigation(&mut app);
        async fn assert_detail_read(app: &mut App, expected: &str) {
            let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
            assert_eq!(tasks.len(), 1, "one actual detail load per navigation");
            let mut task = tasks.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let run = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
            let respond = async {
                let Ivk::GetLibrary(reply, args) = rx.recv().await.unwrap() else {
                    panic!("detail read")
                };
                assert_eq!(args.ids, Some(vec![expected.to_owned()]));
                reply
                    .send(Err(anyhow::anyhow!("fixture stops after observing target")))
                    .unwrap();
            };
            let (_result, ()) = tokio::join!(run, respond);
        }
        assert_detail_read(&mut app, "created-a").await;
        let child = lianyin_share::structs::library::LibraryMeta {
            id: "child-b".into(),
            name: "Child B".into(),
            path: "/a/b".into(),
            ..default()
        };
        app.world_mut().resource_mut::<ResLibraryDetailContext>().meta = Some(child.clone());
        crate::router_setup::push_page_fixture(app.world_mut(), R_LIBRARY_DETAIL, library_detail_args(&child, None));
        crate::router_setup::test_support::settle_navigation(&mut app);
        assert_detail_read(&mut app, "child-b").await;
        with_page_navigation(app.world_mut(), |nav| assert!(nav.back()));
        crate::router_setup::test_support::settle_navigation(&mut app);
        assert_detail_read(&mut app, "created-a").await;
    }

    #[tokio::test]
    async fn catalog_update_acquire_survives_card_and_dialog_removal_without_navigation() {
        let mut app = app();
        add_modals(&mut app);
        let i18n = app.world().resource::<I18n>().clone();
        let icons = app
            .world()
            .resource::<crate::plugin::svg_icon::ResSvgIcons>()
            .icons
            .clone();
        let library = lianyin_share::structs::library::Library::empty("remote-library".into());
        let card = app
            .world_mut()
            .spawn(crate::ui::view::library::tab_handlers::remote_library_card(
                &library, "peer", icons, &i18n,
            ))
            .id();
        let details = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find(|(_, name)| name.as_str() == "remote_library_details")
            .unwrap()
            .0;
        app.world_mut().trigger(TapActivate { entity: details });
        app.update();
        let mut lookup = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = lookup.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
        let respond = async {
            let Ivk::GetLibrary(reply, request) = rx.recv().await.unwrap() else {
                panic!("existing lookup");
            };
            assert!(request.ids.is_none());
            reply.send(Ok(vec![])).unwrap();
        };
        let (result, ()) = tokio::join!(run, respond);
        result.unwrap().apply(app.world_mut());
        let button = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find(|(_, name)| name.as_str() == "remote_library_subscribe")
            .unwrap()
            .0;
        app.world_mut().trigger(TapActivate { entity: button });
        app.world_mut().flush();
        let mut acquire = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let overlay = app.world().resource::<ds::OpenOverlays>().top().unwrap();
        app.world_mut().trigger(RequestClose { source: overlay });
        app.update();
        app.update();
        assert!(
            app.world().get_entity(overlay).is_err(),
            "the actual independent dialog subtree is removed"
        );
        assert!(app.world().get_entity(button).is_err());
        app.world_mut().entity_mut(card).despawn();
        app.world_mut().flush();
        let mut finished = view("initial", 4, CatalogUpdatePhase::Finished);
        finished.target = CatalogUpdateTarget::Library("created-library".into());
        finished.counts.failed = 2;
        finished.failed_scopes.push(CatalogUpdateFailedScope {
            kind: CatalogUpdateFailedScopeKind::Details,
            display_name: "Failed folder".into(),
            count: 2,
        });
        app.world_mut()
            .trigger(crate::ui::ui_event::CatalogUpdateChanged(finished.clone()));
        let mut initial = finished.clone();
        initial.revision = 1;
        initial.phase = CatalogUpdatePhase::Fetching;
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = acquire.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
        let respond = async {
            let Ivk::FavoriteRemoteLibrary(reply, request) = rx.recv().await.unwrap() else {
                panic!("subscribe");
            };
            assert_eq!(request.endpoint_id, "peer");
            assert_eq!(request.library_id, "remote-library");
            reply
                .send(Ok(CatalogLibraryCreated {
                    library_id: "created-library".into(),
                    initial_update: CatalogInitialUpdate::Started(initial),
                }))
                .unwrap();
        };
        let (result, ()) = tokio::join!(run, respond);
        result.unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CatalogUpdateUi>().operations.front(),
            Some(&finished)
        );
        assert!(app.world().resource::<CatalogUpdateUi>().session.is_none());
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "late completion must neither navigate nor cancel"
        );
        super::super::tests::show(&mut app, finished.target.clone());
        app.update();
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0.contains("Failed folder"))
        );
        let label = app.world().resource::<I18n>().t("catalog-update-retry");
        let button = app
            .world_mut()
            .query::<(&Text, &ChildOf)>()
            .iter(app.world())
            .find(|(text, _)| text.0 == label)
            .map(|(_, parent)| parent.parent())
            .unwrap();
        app.world_mut().trigger(TapActivate { entity: button });
        app.world_mut().flush();
        let mut retry = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = retry.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
        let respond = async {
            let Ivk::RetryCatalogUpdate(reply, request) = rx.recv().await.unwrap() else {
                panic!("retry");
            };
            assert_eq!(request.operation_id, "initial");
            let mut next = view("retry", 1, CatalogUpdatePhase::Fetching);
            next.target = finished.target.clone();
            reply.send(Ok(next)).unwrap();
        };
        let (result, ()) = tokio::join!(run, respond);
        result.unwrap().apply(app.world_mut());
        assert_eq!(
            app.world()
                .resource::<CatalogUpdateUi>()
                .current()
                .unwrap()
                .operation_id,
            "retry"
        );
    }
    #[tokio::test]
    async fn catalog_update_root_existing_opens_local_and_pooled_child_uses_current_binding() {
        use crate::ui::widget::pooled_card_grid::{
            CardDimensions, CardItem, LibraryFolderCardItem, PooledCardData, RemoteCoverContext, create_pooled_card,
        };
        use lianyin_share::structs::library::Library;
        for pooled in [false, true] {
            let mut app = app();
            add_modals(&mut app);
            app.add_plugins(crate::router_setup::TestNavigationPlugin)
                .init_resource::<ResLibraryDetailContext>()
                .insert_resource(crate::ui::viewport::ViewportSize::Medium);
            let i18n = app.world().resource::<I18n>().clone();
            let icons = app
                .world()
                .resource::<crate::plugin::svg_icon::ResSvgIcons>()
                .icons
                .clone();
            let remote_id = if pooled { "current-child" } else { "root" };
            if pooled {
                let placeholder = LibraryFolderCardItem {
                    library_id: "old-child".into(),
                    name: "Old".into(),
                    path: "/old".into(),
                    cover_hash: String::new(),
                    music_count: 0,
                    children_count: 0,
                    remote_context: None,
                };
                let card = app
                    .world_mut()
                    .spawn(create_pooled_card(
                        0,
                        &CardItem::LibraryFolder(placeholder.clone()),
                        1,
                        &CardDimensions {
                            width: 300.0,
                            height: 64.0,
                            gap: 10.0,
                            row_gap: 10.0,
                        },
                        &icons,
                        &i18n,
                    ))
                    .id();
                let current = LibraryFolderCardItem {
                    library_id: remote_id.into(),
                    name: "Current child".into(),
                    remote_context: Some(RemoteCoverContext {
                        endpoint_id: "current-peer".into(),
                        remote_library_id: remote_id.into(),
                    }),
                    ..placeholder
                };
                app.world_mut()
                    .entity_mut(card)
                    .insert(PooledCardData(CardItem::LibraryFolder(current)));
            } else {
                app.world_mut()
                    .spawn(crate::ui::view::library::tab_handlers::remote_library_card(
                        &Library::empty(remote_id.into()),
                        "current-peer",
                        icons,
                        &i18n,
                    ));
            }
            let name = if pooled {
                "remote_folder_details"
            } else {
                "remote_library_details"
            };
            let details = app
                .world_mut()
                .query::<(Entity, &Name)>()
                .iter(app.world())
                .find(|(_, n)| n.as_str() == name)
                .unwrap()
                .0;
            app.world_mut().trigger(TapActivate { entity: details });
            app.update();
            let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let run = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
            let respond = async {
                let Ivk::GetLibrary(reply, _) = rx.recv().await.unwrap() else {
                    panic!("lookup");
                };
                let mut existing = Library::empty("already-local".into());
                existing.private.source = Some(ContentSource {
                    origin_endpoint_id: "current-peer".into(),
                    origin_id: remote_id.into(),
                    mode: SharedContentMode::Favorited,
                    ..default()
                });
                reply.send(Ok(if pooled { vec![] } else { vec![existing] })).unwrap();
            };
            let (result, ()) = tokio::join!(run, respond);
            result.unwrap().apply(app.world_mut());
            let button = app
                .world_mut()
                .query::<(Entity, &Name)>()
                .iter(app.world())
                .find(|(_, n)| n.as_str() == "remote_library_subscribe")
                .unwrap()
                .0;
            if !pooled {
                let label = i18n.t("catalog-update-open-local");
                assert!(
                    app.world_mut()
                        .query::<&Text>()
                        .iter(app.world())
                        .any(|text| text.0 == label)
                );
            }
            app.world_mut().trigger(TapActivate { entity: button });
            app.world_mut().flush();
            let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let run = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx });
            let respond = async {
                match rx.recv().await.unwrap() {
                    Ivk::FavoriteRemoteLibrary(reply, request) if pooled => {
                        assert_eq!(request.endpoint_id, "current-peer");
                        assert_eq!(request.library_id, "current-child");
                        reply
                            .send(Ok(CatalogLibraryCreated {
                                library_id: "local-child".into(),
                                initial_update: CatalogInitialUpdate::Existing,
                            }))
                            .unwrap();
                    }
                    Ivk::GetLibrary(reply, request) if !pooled => {
                        assert_eq!(request.ids, Some(vec!["already-local".into()]));
                        reply.send(Ok(vec![Library::empty("already-local".into())])).unwrap();
                    }
                    _ => panic!("existing root opens; newly bound child subscribes its current target"),
                }
            };
            let (result, ()) = tokio::join!(run, respond);
            result.unwrap().apply(app.world_mut());
            app.world_mut().flush();
            assert!(app.world().resource::<Tasks>().0.is_empty());
            if !pooled {
                crate::router_setup::test_support::settle_navigation(&mut app);
                let context = app.world().resource::<ResLibraryDetailContext>();
                assert_eq!(
                    context.meta.as_ref().map(|meta| meta.id.as_str()),
                    Some("already-local")
                );
                assert!(
                    context.endpoint_id.is_none(),
                    "existing subscription opens the returned local target"
                );
            }
        }
    }
}
